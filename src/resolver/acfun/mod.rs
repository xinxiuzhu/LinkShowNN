//! AcFun 视频：公开页面的 videoInfo 描述稿件与当前分 P，ksPlayJson 提供 HLS。
//! 只读取 JSON，不执行页面脚本；播放签名及同档 CDN 备用顺序原样保留。

mod content;
mod state;

use anyhow::{Result, ensure};
use url::Url;

use crate::resolver::{
    Platform, Resolved, adapter::PlatformAdapter, fetch::PageFetcher,
    url_policy::validate_platform_url,
};

pub struct AcFunAdapter {
    fetcher: PageFetcher,
    quality: u32,
}

impl AcFunAdapter {
    pub fn new(fetcher: PageFetcher, quality: &str) -> Self {
        let quality = quality.trim_end_matches(['p', 'P']).parse().unwrap_or(720);
        Self { fetcher, quality }
    }
}

#[async_trait::async_trait]
impl PlatformAdapter for AcFunAdapter {
    fn platform(&self) -> Platform {
        Platform::AcFun
    }

    async fn resolve(&self, url: &Url) -> Result<Resolved> {
        let requested = state::Target::parse(url)?;
        let page = self
            .fetcher
            .get_http_page_with_user_agent(
                url,
                Platform::AcFun,
                None,
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36",
            )
            .await?;
        validate_platform_url(&page.url, Platform::AcFun)?;
        ensure!(
            state::Target::parse(&page.url)? == requested,
            "AcFun 视频页面重定向到其他稿件或分 P"
        );
        Ok(Resolved::new(state::parse(
            &page.html,
            &requested,
            self.quality,
        )?))
    }
}

#[cfg(test)]
mod tests;
