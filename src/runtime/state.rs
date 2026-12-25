//! 插件运行时状态。
//!
//! 所有可变状态都收在这里，由 `Mutex` 保护。锁只在同步块内持有，绝不跨越
//! await——需要 await 的资源先在锁内克隆出来再放锁。

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Instant,
};

use anyhow::Result;
use nuono_plugin::{
    PluginConfigUpdates, PluginTaskScope, Subscriptions, media_link::PluginMediaLinks, prelude::*,
};

use crate::{
    auth::{BilibiliLogin, music::MusicLogin},
    config::ResolverConfig,
    download::{CacheCleaner, DownloadManager},
    live::LivePoller,
    render::CardRenderer,
    resolver::ParserManager,
    runtime::metrics::Metrics,
};

#[derive(Default)]
pub struct RuntimeState {
    pub config: ResolverConfig,
    /// 绑定宿主的实时配置句柄：事件上下文内自动读取个人或群级生效覆盖，后台任务回退站点默认。
    pub(crate) live_config: LiveConfig<ResolverConfig>,
    pub(crate) config_updates: PluginConfigUpdates,
    pub parser: Option<ParserManager>,
    pub renderer: Option<CardRenderer>,
    pub last_calls: HashMap<String, Instant>,
    pub metrics: Metrics,
    pub tasks: Option<Arc<PluginTaskScope>>,
    pub downloads: Option<DownloadManager>,
    pub(crate) cache_cleaner: CacheCleaner,
    /// Cover media encoding through the platform receipt; ready files wait on disk.
    pub(crate) media_delivery_slots: Option<Arc<tokio::sync::Semaphore>>,
    pub subscriptions: Subscriptions,
    pub live_poller: LivePoller,
    pub host_bot: Option<Arc<Bot>>,
    /// Host-issued short-lived media links; unsupported hosts leave this empty and the
    /// `url` transport reports an actionable error.
    pub media_links: PluginMediaLinks,
    pub(crate) bili_login: Option<Arc<BilibiliLogin>>,
    pub(crate) ncm_login: Option<Arc<MusicLogin>>,
    pub(crate) qqmusic_login: Option<Arc<MusicLogin>>,
    pub(crate) auth_mutations: Arc<tokio::sync::Mutex<()>>,
}

/// 在锁内跑一个同步闭包并放锁。
///
/// 闭包不是 async，所以类型系统保证锁不会跨 await 持有。中毒锁统一转成错误，
/// 免得每个调用点各写一遍 `map_err`。
pub fn with<T>(
    state: &Mutex<RuntimeState>,
    apply: impl FnOnce(&mut RuntimeState) -> T,
) -> Result<T> {
    let mut guard = state
        .lock()
        .map_err(|_| anyhow::anyhow!("resolver state lock poisoned"))?;
    Ok(apply(&mut guard))
}
