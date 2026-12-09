//! 库街区：匿名 H5 帖子详情、结构化正文及官方视频播放授权。

use anyhow::{Context, Result, ensure};
use reqwest::{Response, header};
use serde_json::{Value, json};
use tracing::warn;
use url::Url;

use crate::download::{DownloadCandidate, DownloadFormat, SkipReason};
use crate::resolver::{Card, MediaInfo, Platform, Resolved, ResolvedContent};
use crate::resolver::{adapter::PlatformAdapter, fetch::PageFetcher, page::strip_html, url_policy};

mod video;

const POST_DETAIL_API: &str = "https://api.kurobbs.com/forum/getPostDetail";
const WEB_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

pub struct KurobbsAdapter {
    fetcher: PageFetcher,
    device: String,
    quality: Option<u64>,
}

impl KurobbsAdapter {
    pub fn new(fetcher: PageFetcher) -> Self {
        Self {
            fetcher,
            device: uuid::Uuid::new_v4().simple().to_string(),
            quality: None,
        }
    }

    pub fn with_quality(mut self, quality: &str) -> Self {
        self.quality = quality
            .strip_suffix('P')
            .and_then(|value| value.parse().ok())
            .filter(|edge| *edge > 0);
        self
    }

    fn request(&self, endpoint: &str, fields: &[(&str, &str)]) -> Result<reqwest::RequestBuilder> {
        url_policy::validate_platform_url(&Url::parse(endpoint)?, Platform::Kurobbs)?;
        Ok(self
            .fetcher
            .client()
            .post(endpoint)
            .header(header::REFERER, Platform::Kurobbs.media_referer())
            .header(header::USER_AGENT, WEB_USER_AGENT)
            .header("version", "2.5.1")
            .header("source", "h5")
            .header("devCode", &self.device)
            .form(fields))
    }

    async fn api(&self, endpoint: &str, fields: &[(&str, &str)]) -> Result<Value> {
        let response = self
            .request(endpoint, fields)?
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        let value = read_json(response).await?;
        ensure!(
            value["code"].as_u64() == Some(200) && value["success"].as_bool() == Some(true),
            "库街区接口未返回成功状态（code={}）",
            value["code"].as_i64().unwrap_or(-1)
        );
        Ok(value)
    }
}

#[async_trait::async_trait]
impl PlatformAdapter for KurobbsAdapter {
    fn platform(&self) -> Platform {
        Platform::Kurobbs
    }

    async fn resolve(&self, url: &Url) -> Result<Resolved> {
        url_policy::validate_platform_url(url, Platform::Kurobbs)?;
        let id = post_id(url).context("库街区链接未找到帖子 ID")?;
        let value = self
            .api(
                POST_DETAIL_API,
                &[
                    ("postId", &id),
                    ("isOnlyPublisher", "0"),
                    ("showOrderType", "2"),
                ],
            )
            .await?;
        let post = value
            .pointer("/data/postDetail")
            .filter(|post| post.is_object())
            .context("库街区接口未返回帖子详情")?;
        let mut media = map_post(post, &id, url)?;
        let mut format = DownloadFormat::Direct;
        if let Some(video_id) = post["videoId"].as_str().filter(|id| !id.is_empty())
            && post["canPlay"].as_bool() != Some(false)
        {
            match video::resolve(self, video_id, &id).await {
                Ok(stream) => {
                    media.video_url = Some(stream.url);
                    media.video_duration_seconds = stream.duration;
                    media.video_quality = stream.quality;
                    media.video_cache_identity = Some(stream.identity);
                    format = stream.format;
                }
                Err(error) => {
                    warn!(%error, "kurobbs video playback unavailable; retaining post metadata")
                }
            }
        }
        Ok(Resolved::new(KurobbsContent { media, format }))
    }
}

async fn read_json(mut response: Response) -> Result<Value> {
    ensure!(
        response.status().is_success(),
        "库街区播放或帖子接口返回 HTTP {}",
        response.status()
    );
    ensure!(
        response
            .content_length()
            .is_none_or(|size| size <= MAX_BODY_BYTES as u64),
        "库街区响应超过大小限制"
    );
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        ensure!(
            chunk.len() <= MAX_BODY_BYTES.saturating_sub(body.len()),
            "库街区响应超过大小限制"
        );
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).context("库街区接口未返回有效 JSON")
}

fn post_id(url: &Url) -> Option<String> {
    let parts: Vec<_> = url
        .path_segments()?
        .filter(|part| !part.is_empty())
        .collect();
    let id = if let Some(id) = parts
        .windows(2)
        .find_map(|pair| (pair[0] == "post").then_some(pair[1]))
    {
        id.to_owned()
    } else if url.path() == "/postDetail" {
        url.query_pairs()
            .find(|(key, _)| key == "postId")?
            .1
            .into_owned()
    } else {
        return None;
    };
    (!id.is_empty() && id.len() <= 20 && id.bytes().all(|byte| byte.is_ascii_digit())).then_some(id)
}

fn media_url(value: &Value) -> Option<String> {
    let text = value.as_str()?.trim();
    let url = Url::parse(text).ok()?;
    url_policy::validate_public_url(&url).ok()?;
    Some(text.to_owned())
}

fn rich_content(content: &Value) -> (String, Vec<String>) {
    let parsed = content
        .as_str()
        .and_then(|text| serde_json::from_str::<Value>(text).ok());
    let content = parsed.as_ref().unwrap_or(content);
    let Some(blocks) = content.as_array() else {
        return (
            content.as_str().map(strip_html).unwrap_or_default(),
            Vec::new(),
        );
    };
    let mut text = String::new();
    let mut images = Vec::new();
    for block in blocks {
        if let Some(insert) = block.get("insert") {
            if let Some(value) = insert.as_str() {
                text.push_str(value);
            } else if let Some(url) = media_url(&insert["image"]) {
                images.push(url);
            }
        } else if block["contentType"].as_u64() == Some(1) {
            if let Some(value) = block["content"].as_str().filter(|value| !value.is_empty()) {
                text.push_str(value);
            } else if let Some(children) = block["children"].as_array() {
                for child in children {
                    if child["type"].as_u64() == Some(1) {
                        text.push_str(child["content"].as_str().unwrap_or_default());
                    }
                }
            }
            text.push('\n');
        } else if block
            .get("contentType")
            .is_none_or(|kind| kind.as_u64() == Some(2))
            && block["isAbnormal"].as_bool() != Some(true)
            && let Some(url) = media_url(&block["url"])
        {
            images.push(url);
        }
    }
    let mut unique = Vec::new();
    for image in images {
        if !unique.contains(&image) {
            unique.push(image);
        }
    }
    (text.trim().to_owned(), unique)
}

fn map_post(post: &Value, expected: &str, source: &Url) -> Result<MediaInfo> {
    let id = post["id"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| post["id"].as_u64().map(|id| id.to_string()));
    ensure!(
        id.as_deref() == Some(expected),
        "库街区返回的帖子 ID 与请求不一致"
    );
    ensure!(
        post["isDown"].as_bool() != Some(true) && post["isHide"].as_bool() != Some(true),
        "库街区帖子当前不可见"
    );
    let title = post["postTitle"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .context("库街区帖子没有标题")?;
    let (mut text, images) = rich_content(&post["postContent"]);
    if text.is_empty() {
        text = post["postNewH5Content"]
            .as_str()
            .or_else(|| post["postH5Content"].as_str())
            .map(strip_html)
            .unwrap_or_default()
            .trim()
            .to_owned();
    }
    let covers: Vec<_> = post["coverImages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|image| media_url(&image["url"]))
        .collect();
    let is_video = post["videoId"].as_str().is_some_and(|id| !id.is_empty());
    let cover_url = covers.first().cloned();
    let images = if is_video {
        Vec::new()
    } else if images.is_empty() {
        covers
    } else {
        images
    };
    Ok(MediaInfo {
        title: Some(title.into()),
        description: (!text.is_empty()).then_some(text),
        cover_url,
        images,
        is_video,
        author: post["userName"]
            .as_str()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned),
        avatar_url: media_url(&post["headCodeUrl"]),
        published_at: post["createTimestamp"]
            .as_i64()
            .filter(|time| *time > 0)
            .map(|time| time / 1000),
        source_url: source.to_string(),
        platform: Platform::Kurobbs,
        raw: json!({"platform":"kurobbs","post_id":expected}),
        ..Default::default()
    })
}

#[derive(Debug)]
struct KurobbsContent {
    media: MediaInfo,
    format: DownloadFormat,
}
impl ResolvedContent for KurobbsContent {
    fn card(&self) -> Card {
        self.media.card()
    }
    fn filter_text(&self) -> String {
        self.media.filter_text()
    }
    fn download_candidate(&self, maximum_duration: u64) -> Option<DownloadCandidate> {
        let mut candidate = self.media.download_candidate(maximum_duration)?;
        if matches!(self.format, DownloadFormat::Hls { .. }) {
            candidate.format = DownloadFormat::Hls { maximum_duration };
        }
        Some(candidate)
    }
    fn skip_reason(&self, maximum_duration: u64) -> Option<SkipReason> {
        self.media.skip_reason(maximum_duration)
    }
}

#[cfg(test)]
mod tests;
