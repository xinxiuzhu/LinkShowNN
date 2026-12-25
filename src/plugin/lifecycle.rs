//! 宿主资源装配、启停及事件入口。

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result};
use nuono_plugin::{
    PluginMessageListener, SubscriptionTargetKind, SubscriptionTopicSpec, prelude::*,
};
use tokio::sync::Semaphore;
use tracing::debug;

use crate::{
    auth::{
        BilibiliLogin, database_store,
        music::{MusicLogin, MusicPlatform},
        ncm::NcmQrClient,
        qqmusic::QqMusicQrClient,
    },
    config::ResolverConfig,
    download::DownloadManager,
    live,
    render::CardRenderer,
    resolver::{ParserManager, SessionCookies},
    runtime::{pipeline, state::RuntimeState},
};

use super::{LinkShowNN, commands::registered_commands};

/// 挂载后的 LinkShowNN 运行期实例，持有宿主上下文初始化完成的全部资源。
pub(super) struct MountedLinkShowNN {
    state: Arc<Mutex<RuntimeState>>,
    live_config: LiveConfig<ResolverConfig>,
    limiter: Arc<Semaphore>,
    running: bool,
    /// 保存宿主分配的插件数据目录，配置热更新时用于重建下载配置。
    data_dir: PathBuf,
}

impl MountedLinkShowNN {
    fn effective_config_and_parser(&self) -> Result<(Arc<ResolverConfig>, ParserManager)> {
        let config = self.live_config.snapshot()?;
        let state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("resolver state lock poisoned"))?;
        Ok((
            config,
            state
                .parser
                .clone()
                .context("resolver parser is not loaded")?,
        ))
    }

    async fn stop_background(&self) -> Result<()> {
        let (tasks, poller, cache_cleaner, login, ncm_login, qqmusic_login) = {
            let state = self
                .state
                .lock()
                .map_err(|_| anyhow::anyhow!("resolver state lock poisoned"))?;
            (
                state.tasks.clone(),
                state.live_poller.clone(),
                state.cache_cleaner.clone(),
                state.bili_login.clone(),
                state.ncm_login.clone(),
                state.qqmusic_login.clone(),
            )
        };
        // 先关闭宿主任务作用域：启用期间注册的后台任务可能仍在等待业务放行，无法收到自身的取消信号。
        if let Some(tasks) = tasks {
            tasks.shutdown().await;
        }
        cache_cleaner.stop().await;
        if let Some(login) = login {
            login.shutdown().await;
        }
        for login in [ncm_login, qqmusic_login].into_iter().flatten() {
            login.shutdown().await;
        }
        poller.stop().await;
        Ok(())
    }

    async fn configure_cache_cleanup(&self) -> Result<()> {
        let (cleaner, tasks, directory, hours, max_bytes) = {
            let state = self
                .state
                .lock()
                .map_err(|_| anyhow::anyhow!("resolver state lock poisoned"))?;
            (
                state.cache_cleaner.clone(),
                state.tasks.clone(),
                state
                    .downloads
                    .as_ref()
                    .map(|manager| manager.media_dir().to_owned()),
                state.config.cache_cleanup_hours,
                state
                    .downloads
                    .as_ref()
                    .map_or(0, DownloadManager::cache_limit_bytes),
            )
        };
        let (Some(tasks), Some(directory)) = (tasks, directory) else {
            return Ok(());
        };
        cleaner
            .configure_with_capacity(
                &tasks,
                directory,
                std::time::Duration::from_secs(hours * 3600),
                max_bytes,
            )
            .await
    }
}

#[async_trait]
impl Plugin for LinkShowNN {
    fn describe(&self) -> PluginDescriptor {
        PluginDescriptor::new(
            "LinkShowNN",
            env!("CARGO_PKG_VERSION"),
            "多平台链接解析、图文卡片渲染与音视频下载插件",
        )
        .display_name("LinkShowNN")
        .config::<ResolverConfig>()
        .prefix(["url"])
        .auto_listen(true)
        .min_permission(PermissionLevel::Everyone)
        .area(PluginArea::All)
        .message_listener(
            PluginMessageListener::new("自动解析链接和 JSON 分享卡片")
                .with_text_pattern(r"(?i)https?://")
                .expect("static URL pattern")
                .with_segment_types(["json"]),
        )
        .subscription_topic(
            SubscriptionTopicSpec::group_subject(
                live::LIVE_SUBSCRIPTION_TOPIC,
                "B站直播开播提醒",
                "轮询指定 B 站直播间开播状态，开播时自动向对应会话推送提醒",
            )
            .supported_targets([
                SubscriptionTargetKind::Group,
                SubscriptionTargetKind::Channel,
                SubscriptionTargetKind::Private,
            ])
            .schedule_hint("按插件直播轮询间隔持续检测，开播后自动推送"),
        )
    }

    async fn mount(&self, ctx: PluginContext) -> NuonoResult<MountedPlugin> {
        ctx.ensure_data_dir().await?;
        let live_config = ctx.live_config::<ResolverConfig>()?;
        let config = live_config.get()?;
        debug!(
            enable_media_download = config.enable_media_download,
            video_max_mb = config.video_max_mb,
            download_queue_limit = config.download_queue_limit,
            "URL 解析器运行配置已加载"
        );
        let state = Arc::new(Mutex::new(RuntimeState::default()));
        let credential_store = database_store(ctx.secrets().clone());
        let saved = BilibiliLogin::read_saved(&credential_store).await?;
        let ncm_saved = MusicLogin::read_saved(MusicPlatform::Ncm, &credential_store).await?;
        let qqmusic_saved =
            MusicLogin::read_saved(MusicPlatform::QqMusic, &credential_store).await?;
        let parser = if saved.is_none() && ncm_saved.is_none() && qqmusic_saved.is_none() {
            ParserManager::new(config.clone())?
        } else {
            ParserManager::with_sessions(
                config.clone(),
                SessionCookies {
                    bili: saved.as_ref().map(crate::auth::Credentials::cookie_header),
                    ncm: ncm_saved
                        .as_ref()
                        .map(|session| session.cookie_header().to_owned()),
                    qqmusic: qqmusic_saved
                        .as_ref()
                        .map(|session| session.cookie_header().to_owned()),
                },
            )?
        };
        let login = BilibiliLogin::new(
            &state,
            ctx.tasks().clone(),
            ctx.permission_manager().clone(),
            credential_store.clone(),
            saved.as_ref(),
            &config.proxy,
        )?;
        let proxy = (!config.proxy.trim().is_empty()).then_some(config.proxy.as_str());
        let ncm_login = MusicLogin::new(
            MusicPlatform::Ncm,
            &state,
            ctx.tasks().clone(),
            ctx.permission_manager().clone(),
            credential_store.clone(),
            Arc::new(NcmQrClient::new(proxy)?),
            ncm_saved.as_ref(),
        );
        let qqmusic_login = MusicLogin::new(
            MusicPlatform::QqMusic,
            &state,
            ctx.tasks().clone(),
            ctx.permission_manager().clone(),
            credential_store,
            Arc::new(QqMusicQrClient::new(proxy)?),
            qqmusic_saved.as_ref(),
        );
        // 始终装配轻量渲染器，即使站点默认关闭图文卡片，个人或群覆盖开启后仍可立即渲染。
        let renderer = Some(CardRenderer::new(&config.proxy, ctx.tasks().clone())?);
        let downloads = DownloadManager::new(
            (!config.proxy.is_empty()).then_some(config.proxy.as_str()),
            config.download_concurrent_limit,
            config.download_queue_limit,
            config.video_max_mb,
            config.resolve_media_dir(ctx.data_dir()),
        )?
        .with_cache_cleanup_hours(config.cache_cleanup_hours)
        .with_cache_max_mb(config.cache_max_mb);
        let concurrent_limit = config.concurrent_limit;
        {
            let mut guard = state
                .lock()
                .map_err(|_| anyhow::anyhow!("resolver state lock poisoned"))?;
            guard.config = config;
            guard.live_config = live_config.clone();
            guard.config_updates = ctx.config_updates().clone();
            guard.parser = Some(parser);
            guard.renderer = renderer;
            guard.downloads = Some(downloads);
            guard.media_delivery_slots = Some(Arc::new(Semaphore::new(1)));
            guard.subscriptions = ctx.subscriptions().clone();
            guard.host_bot = ctx.bot().cloned();
            guard.media_links = ctx.media_links().clone();
            guard.tasks = Some(ctx.tasks().clone());
            guard.bili_login = Some(login);
            guard.ncm_login = Some(ncm_login);
            guard.qqmusic_login = Some(qqmusic_login);
        }
        let commands = registered_commands(&state);
        let mounted = MountedLinkShowNN {
            state,
            live_config,
            limiter: Arc::new(Semaphore::new(concurrent_limit)),
            running: false,
            data_dir: ctx.data_dir().to_path_buf(),
        };
        Ok(MountedPlugin::new()
            .with_commands(commands)
            .with_lifecycle(mounted))
    }
}

#[async_trait]
impl MountedLifecycle for MountedLinkShowNN {
    async fn on_config_changed(&mut self, value: &serde_json::Value) -> NuonoResult<()> {
        let config = ResolverConfig::load(value.clone())?;
        let mutations = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("resolver state lock poisoned"))?
            .auth_mutations
            .clone();
        // 登录控制器也会重建同一个 parser；必须先拿到共享变更锁再读取最新会话并持续持有到发布完成，
        // 避免并发登录把旧配置写回运行态。
        let _mutation = mutations.lock().await;
        let (sessions, tasks, poller, restart_live) = {
            let state = self
                .state
                .lock()
                .map_err(|_| anyhow::anyhow!("resolver state lock poisoned"))?;
            let sessions = state
                .parser
                .as_ref()
                .context("resolver parser is not loaded")?
                .session_cookies();
            let tasks = state
                .tasks
                .clone()
                .context("resolver tasks are not loaded")?;
            if tasks.is_closed() {
                return Err(NuonoError::Conflict("resolver task scope is closed".into()));
            }
            let previous = &state.config;
            (
                sessions,
                tasks,
                state.live_poller.clone(),
                previous.live_enabled != config.live_enabled
                    || previous.live_poll_interval != config.live_poll_interval
                    || previous.proxy != config.proxy
                    || previous.bili_cookie != config.bili_cookie,
            )
        };

        // 先构建全部可能失败的新资源再统一发布，进行中的下载沿用旧快照，新请求使用新快照。
        let parser = ParserManager::with_sessions(config.clone(), sessions)?;
        let renderer = Some(CardRenderer::new(&config.proxy, tasks.clone())?);
        let downloads = DownloadManager::new(
            (!config.proxy.trim().is_empty()).then_some(config.proxy.as_str()),
            config.download_concurrent_limit,
            config.download_queue_limit,
            config.video_max_mb,
            config.resolve_media_dir(&self.data_dir),
        )?
        .with_cache_cleanup_hours(config.cache_cleanup_hours)
        .with_cache_max_mb(config.cache_max_mb);
        let limiter = Arc::new(Semaphore::new(config.concurrent_limit));
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| anyhow::anyhow!("resolver state lock poisoned"))?;
            if tasks.is_closed() {
                return Err(NuonoError::Conflict("resolver task scope is closed".into()));
            }
            state.config = config.clone();
            state.parser = Some(parser);
            state.renderer = renderer;
            state.downloads = Some(downloads);
            // 配置热更新期间保留原有传输信号量、任务作用域、登录控制器、订阅与统计计数。
            self.limiter = limiter;
        }
        if self.running && restart_live {
            // 关闭直播功能时单独停止轮询协程，绝不关闭整个插件共享的任务作用域。
            poller.stop().await;
            live::start_polling(&self.state).await?;
        }
        if self.running {
            self.configure_cache_cleanup().await?;
        }
        debug!(
            enable_media_download = config.enable_media_download,
            video_duration_maximum = config.video_duration_maximum,
            video_max_mb = config.video_max_mb,
            "URL 解析器运行配置已更新"
        );
        Ok(())
    }

    async fn on_enable(&mut self) -> NuonoResult<()> {
        if self.running {
            return Ok(());
        }
        self.configure_cache_cleanup().await?;
        live::start_polling(&self.state).await?;
        self.running = true;
        Ok(())
    }

    async fn on_disable(&mut self) -> NuonoResult<()> {
        self.running = false;
        self.stop_background().await?;
        Ok(())
    }

    async fn on_unload(&mut self) -> NuonoResult<()> {
        self.on_disable().await
    }

    async fn on_event(&self, event: &Event) -> NuonoResult<PluginResponse> {
        if event.post_type() != "message" {
            return Ok(PluginResponse::Continue);
        }
        let (config, parser) = self.effective_config_and_parser()?;
        Ok(pipeline::run(&self.state, &self.limiter, event, &config, &parser).await?)
    }

    async fn on_message_listen(&self, event: &Event) -> NuonoResult<PluginResponse> {
        let (config, parser) = self.effective_config_and_parser()?;
        Ok(pipeline::run(&self.state, &self.limiter, event, &config, &parser).await?)
    }
}

#[cfg(test)]
mod tests;
