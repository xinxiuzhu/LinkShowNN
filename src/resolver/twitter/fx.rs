//! Map the FxTwitter v2 post payload into the shared gallery and download models.

use std::cmp::Reverse;

use anyhow::{Result, ensure};
use serde::Deserialize;
use url::Url;

use super::TwitterPost;
use crate::resolver::{Card, CardMetadata, CardPoster, MediaInfo, Platform};

#[derive(Deserialize)]
pub(super) struct FxResponse {
    code: u16,
    status: FxStatus,
}

#[derive(Deserialize)]
struct FxStatus {
    id: String,
    text: String,
    created_timestamp: Option<i64>,
    views: Option<u64>,
    replies: Option<u64>,
    reposts: Option<u64>,
    quotes: Option<u64>,
    likes: Option<u64>,
    bookmarks: Option<u64>,
    author: FxAuthor,
    media: Option<FxMedia>,
}

#[derive(Deserialize)]
struct FxAuthor {
    name: String,
    avatar_url: Option<String>,
    #[serde(default)]
    protected: bool,
}

#[derive(Deserialize)]
struct FxMedia {
    #[serde(default)]
    all: Vec<FxAttachment>,
    #[serde(default)]
    photos: Vec<FxAttachment>,
    #[serde(default)]
    videos: Vec<FxAttachment>,
}

impl FxMedia {
    fn attachments(self) -> Vec<FxAttachment> {
        if self.all.is_empty() {
            self.photos.into_iter().chain(self.videos).collect()
        } else {
            self.all
        }
    }
}

#[derive(Deserialize)]
struct FxAttachment {
    #[serde(rename = "type", default)]
    kind: FxKind,
    url: Option<String>,
    thumbnail_url: Option<String>,
    duration: Option<f64>,
    #[serde(default)]
    formats: Vec<FxFormat>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FxKind {
    #[default]
    Photo,
    #[serde(alias = "animated_gif")]
    Gif,
    Video,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
struct FxFormat {
    url: String,
    bitrate: Option<u64>,
}

impl FxAttachment {
    fn mp4_sources(&self) -> impl Iterator<Item = String> {
        let mut formats = self.formats.iter().collect::<Vec<_>>();
        formats.sort_by_key(|format| Reverse(format.bitrate));
        self.url
            .iter()
            .chain(formats.into_iter().map(|format| &format.url))
            .filter_map(|raw| {
                let url = cdn_url(raw, "video.twimg.com")?;
                url.path()
                    .rsplit_once('.')
                    .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("mp4"))
                    .then(|| url.into())
            })
    }

    fn video(&self) -> MediaInfo {
        let mut sources = self.mp4_sources();
        MediaInfo {
            platform: Platform::Twitter,
            is_video: true,
            cover_url: self.thumbnail_url.as_deref().and_then(image_url),
            video_url: sources.next(),
            video_fallback_urls: sources.collect(),
            video_duration_seconds: self
                .duration
                .filter(|duration| duration.is_finite() && *duration > 0.0)
                .map(|duration| duration.ceil() as u64),
            ..Default::default()
        }
    }
}

impl FxResponse {
    pub(super) fn into_post(self, source: &Url, expected_id: &str) -> Result<TwitterPost> {
        let post = self.status;
        ensure!(
            self.code == 200 && post.id == expected_id,
            "FxTwitter post ID or status mismatch"
        );
        ensure!(!post.author.protected, "FxTwitter post is protected");

        let mut card = Card::new();
        let mut video: Option<MediaInfo> = None;
        for attachment in post.media.into_iter().flat_map(FxMedia::attachments) {
            match attachment.kind {
                FxKind::Photo => {
                    card = card.image_opt(attachment.url.as_deref().and_then(image_url));
                }
                FxKind::Gif => {
                    if let Some(url) = attachment.mp4_sources().next() {
                        card = card.animation(url);
                    }
                }
                FxKind::Video if video.as_ref().is_none_or(|media| media.video_url.is_none()) => {
                    video = Some(attachment.video());
                }
                FxKind::Video | FxKind::Unknown => {}
            }
        }
        let gallery = card.image_urls().next().is_some();
        ensure!(
            !post.text.trim().is_empty() || gallery || video.is_some(),
            "FxTwitter post has no text or media"
        );
        let cover = video
            .as_ref()
            .filter(|_| !gallery)
            .and_then(|media| media.cover_url.clone());
        let poster = CardPoster {
            view_count: post.views,
            comment_count: post.replies,
            like_count: post.likes,
            favorite_count: post.bookmarks,
            // X's repost control totals regular reposts and quotes.
            share_count: post
                .reposts
                .map(|reposts| reposts.saturating_add(post.quotes.unwrap_or_default())),
            ..Default::default()
        };
        let has_statistics = poster != CardPoster::default();
        Ok(TwitterPost {
            card: card
                .with_metadata(CardMetadata {
                    platform: Some(Platform::Twitter),
                    author: Some(post.author.name),
                    avatar_url: post.author.avatar_url.as_deref().and_then(image_url),
                    published_at: post.created_timestamp.filter(|time| *time > 0),
                    source_url: Some(source.to_string()),
                    video_cover_url: cover.clone(),
                    poster: has_statistics.then_some(poster),
                    gallery,
                    ..Default::default()
                })
                .line(post.text)
                .line(source.as_str())
                .image_opt(cover),
            video,
        })
    }
}

fn image_url(raw: &str) -> Option<String> {
    cdn_url(raw, "pbs.twimg.com").map(Into::into)
}

fn cdn_url(raw: &str, host: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    (url.scheme() == "https"
        && url.host_str() == Some(host)
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}
