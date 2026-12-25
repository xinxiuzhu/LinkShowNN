//! 站点装配与链接路由。
//!
//! 配置只在装配时读取，各适配器只接收自己需要的字段。HTTP 客户端的 clone
//! 共享连接池；新增站点无需扩展任何公共运行上下文。

use std::{collections::HashMap, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use reqwest::Client;

use crate::{
    config::ResolverConfig,
    resolver::fetch::PageFetcher,
    resolver::url_policy::MatchedUrl,
    resolver::{Platform, Resolved},
    resolver::{
        acfun::AcFunAdapter,
        adapter::PlatformAdapter,
        bilibili::{BilibiliAdapter, Client as BilibiliClient, LiveInfo},
        douyin::DouyinAdapter,
        douyin::client::DouyinClient,
        kuaishou::KuaishouAdapter,
        kurobbs::KurobbsAdapter,
        ncm::NcmAdapter,
        qq_channel::QqChannelAdapter,
        qqmusic::QqMusicAdapter,
        twitter::TwitterAdapter,
        xiaohongshu::XiaohongshuAdapter,
    },
};

/// 仅保存扫码得到的会话；手动配置仍由各平台装配时选择。
/// 不实现 Debug，避免凭据进入日志。
#[derive(Clone, Default)]
pub(crate) struct SessionCookies {
    pub bili: Option<String>,
    pub ncm: Option<String>,
    pub qqmusic: Option<String>,
}

#[derive(Clone)]
pub struct ParserManager {
    adapters: Arc<HashMap<Platform, Box<dyn PlatformAdapter>>>,
    http: Client,
    fetcher: PageFetcher,
    bili_live: BilibiliClient,
    base: ResolverConfig,
    sessions: SessionCookies,
}

impl ParserManager {
    pub fn new(config: ResolverConfig) -> Result<Self> {
        Self::with_sessions(config, SessionCookies::default())
    }

    /// 数据库中的扫码 Cookie 优先，普通配置仍是用户填写的手动值。
    #[cfg(test)]
    pub(crate) fn with_bili_session(config: ResolverConfig, cookie: Option<&str>) -> Result<Self> {
        Self::with_sessions(
            config,
            SessionCookies {
                bili: cookie.map(str::to_owned),
                ..SessionCookies::default()
            },
        )
    }

    pub(crate) fn with_sessions(config: ResolverConfig, sessions: SessionCookies) -> Result<Self> {
        let mut builder = Client::builder()
            .timeout(Duration::from_secs(15))
            .connect_timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy();
        if !config.proxy.trim().is_empty() {
            builder = builder.proxy(reqwest::Proxy::all(config.proxy.trim())?);
        }
        let bili =
            BilibiliClient::new(sessions.bili.as_deref().or_else(|| {
                (!config.bili_cookie.is_empty()).then_some(config.bili_cookie.as_str())
            }))?
            .with_proxy((!config.proxy.is_empty()).then_some(config.proxy.as_str()))?
            .with_comments(config.render_cards && config.show_comments);
        let http = builder.build()?;
        let fetcher = PageFetcher::new(http.clone());
        let adapters = Platform::all()
            .iter()
            .map(|&platform| {
                // 不写通配分支：新增 Platform 时必须在这里决定依赖与构造方式。
                let adapter: Box<dyn PlatformAdapter> = match platform {
                    Platform::Bilibili => {
                        Box::new(BilibiliAdapter::new(bili.clone(), &config.bili_quality))
                    }
                    Platform::AcFun => {
                        Box::new(AcFunAdapter::new(fetcher.clone(), &config.acfun_quality))
                    }
                    Platform::Douyin => Box::new(
                        DouyinAdapter::new(
                            DouyinClient::new(http.clone(), &config.douyin_cookie)
                                .with_quality(&config.douyin_quality),
                            fetcher.clone(),
                            config.douyin_cookie.clone(),
                        )
                        // 纯文字图集也需要公开统计和评论，不随 PNG 渲染开关关闭。
                        .with_engagement(true),
                    ),
                    Platform::Kuaishou => Box::new(KuaishouAdapter::new(fetcher.clone())),
                    Platform::Xiaohongshu => Box::new(
                        XiaohongshuAdapter::new(fetcher.clone(), config.xhs_cookie.clone())
                            .with_quality(&config.xhs_quality)
                            .with_comments_enabled(config.show_comments),
                    ),
                    Platform::Twitter => {
                        let adapter =
                            TwitterAdapter::new(http.clone(), config.twitter_api_endpoint.clone());
                        Box::new(if config.twitter_fx_enabled {
                            adapter.with_fx()
                        } else {
                            adapter
                        })
                    }
                    Platform::Ncm => Box::new(
                        NcmAdapter::new(http.clone(), config.ncm_api_host.clone())
                            .with_cookie(sessions.ncm.as_deref()),
                    ),
                    Platform::QqMusic => Box::new(QqMusicAdapter::new(
                        http.clone(),
                        sessions.qqmusic.clone().unwrap_or_default(),
                    )),
                    Platform::Kurobbs => Box::new(
                        KurobbsAdapter::new(fetcher.clone()).with_quality(&config.kurobbs_quality),
                    ),
                    Platform::QqChannel => Box::new(QqChannelAdapter::new(fetcher.clone())),
                };
                debug_assert_eq!(
                    adapter.platform(),
                    platform,
                    "registry key and adapter disagree"
                );
                (platform, adapter)
            })
            .collect();
        Ok(Self {
            adapters: Arc::new(adapters),
            http,
            fetcher,
            bili_live: bili,
            base: config,
            sessions,
        })
    }

    pub(crate) fn session_cookies(&self) -> SessionCookies {
        self.sessions.clone()
    }

    pub fn match_url(&self, text: &str) -> Option<MatchedUrl> {
        crate::resolver::url_policy::match_url(text)
    }

    #[cfg(test)]
    pub async fn resolve(&self, matched: &MatchedUrl) -> Result<Resolved> {
        self.resolve_with_config(matched, &self.base).await
    }

    /// 按本次事件的生效配置（含个人/群级覆盖）解析链接；未覆盖平台参数时直接复用常驻适配器。
    pub async fn resolve_with_config(
        &self,
        matched: &MatchedUrl,
        config: &ResolverConfig,
    ) -> Result<Resolved> {
        let content = match matched.platform {
            Platform::Bilibili
                if (config.render_cards && config.show_comments)
                    != (self.base.render_cards && self.base.show_comments)
                    || config.bili_quality != self.base.bili_quality =>
            {
                let client = self
                    .bili_live
                    .clone()
                    .with_comments(config.render_cards && config.show_comments);
                BilibiliAdapter::new(client, &config.bili_quality)
                    .resolve(&matched.url)
                    .await?
            }
            Platform::AcFun if config.acfun_quality != self.base.acfun_quality => {
                AcFunAdapter::new(self.fetcher.clone(), &config.acfun_quality)
                    .resolve(&matched.url)
                    .await?
            }
            Platform::Douyin if config.douyin_quality != self.base.douyin_quality => {
                DouyinAdapter::new(
                    DouyinClient::new(self.http.clone(), &self.base.douyin_cookie)
                        .with_quality(&config.douyin_quality),
                    self.fetcher.clone(),
                    self.base.douyin_cookie.clone(),
                )
                .with_engagement(true)
                .resolve(&matched.url)
                .await?
            }
            Platform::Xiaohongshu
                if config.xhs_quality != self.base.xhs_quality
                    || config.show_comments != self.base.show_comments =>
            {
                XiaohongshuAdapter::new(self.fetcher.clone(), self.base.xhs_cookie.clone())
                    .with_quality(&config.xhs_quality)
                    .with_comments_enabled(config.show_comments)
                    .resolve(&matched.url)
                    .await?
            }
            Platform::Kurobbs if config.kurobbs_quality != self.base.kurobbs_quality => {
                KurobbsAdapter::new(self.fetcher.clone())
                    .with_quality(&config.kurobbs_quality)
                    .resolve(&matched.url)
                    .await?
            }
            _ => {
                self.adapters
                    .get(&matched.platform)
                    .context("platform has no registered adapter")?
                    .resolve(&matched.url)
                    .await?
            }
        };
        Ok(content
            .with_original_url(matched.url.as_str())
            .with_comments_visible(config.show_comments))
    }

    /// 直播订阅需要房间状态，使用独立查询入口。
    pub async fn live_room(&self, room_id: u64) -> Result<LiveInfo> {
        self.bili_live.live(room_id).await.map_err(Into::into)
    }

    #[cfg(test)]
    pub(crate) fn bili_cookie_for_test(&self) -> Option<&str> {
        self.bili_live.cookie_for_test()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_every_platform_with_its_own_adapter() {
        let manager = ParserManager::new(ResolverConfig::default()).unwrap();
        assert_eq!(manager.adapters.len(), Platform::all().len());
        for platform in Platform::all() {
            assert_eq!(manager.adapters[platform].platform(), *platform);
            assert!(platform.media_referer().starts_with("https://"));
        }
    }
}
