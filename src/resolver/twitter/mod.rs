//! Twitter/X 帖子。启用 FxTwitter 时读取图文和媒体，oEmbed 提供文字预览。

use std::{sync::OnceLock, time::Duration};

use anyhow::{Context, Result, ensure};
use regex::{Captures, Regex};
use reqwest::{Client, Response, header::USER_AGENT};
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;

use crate::{
    download::{DownloadCandidate, SkipReason},
    resolver::{
        Card, CardMetadata, MediaInfo, Platform, Resolved, ResolvedContent,
        adapter::PlatformAdapter, page::decode_html,
    },
};

mod fx;
use fx::FxResponse;

const FX_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
// FxTwitter returns 401 if the request does not identify its client.
const FX_USER_AGENT: &str = concat!(
    "LinkShowNN/",
    env!("CARGO_PKG_VERSION"),
    " (+",
    env!("CARGO_PKG_REPOSITORY"),
    ")"
);

/// Resolves X posts into text previews, galleries and downloadable videos.
pub struct TwitterAdapter {
    http: Client,
    endpoint: String,
    fx_enabled: bool,
}

impl TwitterAdapter {
    /// Creates an adapter using an oEmbed endpoint for text previews.
    pub fn new(http: Client, endpoint: String) -> Self {
        let endpoint = if endpoint == "https://publish.twitter.com/oembed" {
            // The shared client does not follow redirects.
            "https://publish.x.com/oembed".into()
        } else {
            endpoint
        };
        Self {
            http,
            endpoint,
            fx_enabled: false,
        }
    }

    /// Enables media lookup through the public FxTwitter API.
    pub(crate) fn with_fx(mut self) -> Self {
        self.fx_enabled = true;
        self
    }

    async fn resolve_fx(&self, source: &Url, id: &str) -> Result<TwitterPost> {
        let response = self
            .http
            .get(format!("https://api.fxtwitter.com/2/status/{id}"))
            .header(USER_AGENT, FX_USER_AGENT)
            .timeout(FX_LOOKUP_TIMEOUT)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        read_json::<FxResponse>(response)
            .await?
            .into_post(source, id)
    }
}

#[async_trait::async_trait]
impl PlatformAdapter for TwitterAdapter {
    fn platform(&self) -> Platform {
        Platform::Twitter
    }

    async fn resolve(&self, url: &Url) -> Result<Resolved> {
        if self.fx_enabled
            && let Some(id) = post_id(url)
        {
            match self.resolve_fx(url, id).await {
                Ok(post) => return Ok(Resolved::new(post)),
                Err(error) => tracing::debug!(post_id = id, %error, "FxTwitter lookup failed"),
            }
        }
        let response = self
            .http
            .get(&self.endpoint)
            .query(&[("url", url.as_str()), ("omit_script", "1")])
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        let value = read_json::<Value>(response).await?;
        Ok(Resolved::new(map_oembed(&value, url)?))
    }
}

async fn read_json<T: DeserializeOwned>(mut response: Response) -> Result<T> {
    ensure!(
        response.status().is_success(),
        "X post endpoint returned HTTP {}",
        response.status()
    );
    ensure!(
        response
            .content_length()
            .is_none_or(|size| size <= MAX_BODY_BYTES as u64),
        "X post response exceeds size limit"
    );
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        ensure!(
            chunk.len() <= MAX_BODY_BYTES.saturating_sub(body.len()),
            "X post response exceeds size limit"
        );
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).context("X post endpoint returned invalid JSON")
}

#[derive(Debug)]
struct TwitterPost {
    card: Card,
    video: Option<MediaInfo>,
}

impl ResolvedContent for TwitterPost {
    fn card(&self) -> Card {
        self.card.clone()
    }

    fn filter_text(&self) -> String {
        let author = self.card.metadata().author.as_deref().unwrap_or_default();
        format!("{author}\n{}", self.card.body_text())
    }

    fn download_candidate(&self, maximum_duration: u64) -> Option<DownloadCandidate> {
        self.video.as_ref()?.download_candidate(maximum_duration)
    }

    fn skip_reason(&self, maximum_duration: u64) -> Option<SkipReason> {
        self.video.as_ref()?.skip_reason(maximum_duration)
    }
}

fn post_id(url: &Url) -> Option<&str> {
    static STATUS_PATH: OnceLock<Regex> = OnceLock::new();
    STATUS_PATH
        .get_or_init(|| {
            Regex::new(
                r"^/(?:i/web|[A-Za-z0-9_]+)/status/([0-9]{1,20})(?:/(?:photo|video)/[0-9]+)?/?$",
            )
            .expect("static X post path pattern")
        })
        .captures(url.path())?
        .get(1)
        .map(|id| id.as_str())
}

fn map_oembed(value: &Value, source: &Url) -> Result<TwitterPost> {
    let author = value
        .get("author_name")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .map(str::to_owned);
    let text = value
        .get("html")
        .and_then(Value::as_str)
        .map(embed_text)
        .unwrap_or_default();
    ensure!(
        author.is_some() || !text.is_empty(),
        "X oEmbed response is empty"
    );
    Ok(TwitterPost {
        card: Card::new()
            .with_metadata(CardMetadata {
                platform: Some(Platform::Twitter),
                author,
                source_url: Some(source.to_string()),
                ..Default::default()
            })
            .line(text)
            .line(source.as_str()),
        video: None,
    })
}

fn embed_text(html: &str) -> String {
    static PARAGRAPH: OnceLock<Regex> = OnceLock::new();
    static TAGS: OnceLock<Regex> = OnceLock::new();
    let paragraph = PARAGRAPH
        .get_or_init(|| {
            Regex::new(r"(?is)<p\b[^>]*>(.*?)</p\s*>").expect("static paragraph pattern")
        })
        .captures(html)
        .and_then(|capture| capture.get(1))
        .map_or(html, |body| body.as_str());
    let tags = TAGS.get_or_init(|| {
        Regex::new(r"(?is)<(br)\b[^>]*>|<a\b[^>]*>\s*pic\.twitter\.com/[^<\s]+\s*</a\s*>|<[^>]+>")
            .expect("static embed tag pattern")
    });
    let body = tags.replace_all(
        paragraph,
        |tag: &Captures<'_>| {
            if tag.get(1).is_some() { "\n" } else { "" }
        },
    );
    decode_html(&body.replace("&mdash;", "—")).trim().to_owned()
}

#[cfg(test)]
mod tests;
