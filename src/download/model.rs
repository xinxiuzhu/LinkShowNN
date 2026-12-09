//! 下载意图：平台声明「这个能下」，下载层决定怎么下。
//!
//! 平台不碰并发、临时文件和 FFmpeg，只描述地址、文件名和访问该 CDN 需要的
//! Referer。

use std::{path::PathBuf, sync::Arc};

use crate::download::cache::{self, MediaLease};

/// A verified primary stream identity. Platform adapters must use actual stream
/// specifications, never a title, requested quality or temporary CDN signature.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CacheIdentity {
    pub platform: String,
    pub media_id: String,
    pub part: String,
    pub rendition: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reuse {
    Downloaded,
    Cached,
    Shared,
}

/// 下载产物：媒体本体。
#[derive(Debug, Clone)]
pub struct Downloaded {
    pub path: PathBuf,
    pub(crate) reuse: Reuse,
    /// A fallback may have a different rendition; never publish it under the
    /// primary stream's identity.
    pub(crate) primary_source: bool,
    // Keep the file in use through card gating, encoding and the send receipt.
    _lease: Arc<MediaLease>,
}

impl Downloaded {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            _lease: cache::lease(&path),
            path,
            reuse: Reuse::Downloaded,
            primary_source: true,
        }
    }
}

/// 下载媒体的业务种类；消息协议编码由投递模块负责。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Video,
    Audio,
}

/// Transport is explicit: a playlist must never be published as a video file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadFormat {
    Direct,
    Hls { maximum_duration: u64 },
}

/// 一次待下载的媒体。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadCandidate {
    pub cache_identity: Option<CacheIdentity>,
    /// Only platform-declared mirrors of the exact selected rendition may
    /// share its cache identity after a fallback succeeds.
    pub equivalent_fallbacks: bool,
    pub format: DownloadFormat,
    pub url: String,
    /// 同一媒体的备用源；下载失败才按顺序尝试，最多保留两条。
    pub fallback_urls: Vec<String>,
    /// DASH 分流时的音轨地址，存在则需要与视频合并。
    pub audio_url: Option<String>,
    pub filename: String,
    pub kind: MediaKind,
    /// 媒体 CDN 会拒绝跨站 Referer，所以候选自带其 URL 所属来源站点。
    pub referer: String,
}

impl DownloadCandidate {
    /// 单流视频（progressive MP4）。
    pub fn video(
        url: impl Into<String>,
        filename: impl Into<String>,
        referer: impl Into<String>,
    ) -> Self {
        Self {
            cache_identity: None,
            equivalent_fallbacks: false,
            format: DownloadFormat::Direct,
            url: url.into(),
            fallback_urls: Vec::new(),
            audio_url: None,
            filename: filename.into(),
            kind: MediaKind::Video,
            referer: referer.into(),
        }
    }

    /// Finite HLS video; validated segments are downloaded before local remux.
    pub fn hls(
        url: impl Into<String>,
        filename: impl Into<String>,
        referer: impl Into<String>,
    ) -> Self {
        Self {
            format: DownloadFormat::Hls {
                maximum_duration: 480,
            },
            ..Self::video(url, filename, referer)
        }
    }

    pub fn with_hls_duration_limit(mut self, maximum_duration: u64) -> Self {
        if matches!(self.format, DownloadFormat::Hls { .. }) {
            self.format = DownloadFormat::Hls { maximum_duration };
        }
        self
    }

    /// 单流音频。
    pub fn audio(
        url: impl Into<String>,
        filename: impl Into<String>,
        referer: impl Into<String>,
    ) -> Self {
        Self {
            kind: MediaKind::Audio,
            ..Self::video(url, filename, referer)
        }
    }

    /// 声明音轨分离，下载后需要封装成单文件。
    pub fn with_audio(mut self, audio_url: impl Into<String>) -> Self {
        self.audio_url = Some(audio_url.into());
        self
    }

    pub fn with_cache_identity(
        mut self,
        platform: impl Into<String>,
        media_id: impl Into<String>,
        part: impl Into<String>,
        rendition: impl Into<String>,
    ) -> Self {
        let identity = CacheIdentity {
            platform: platform.into(),
            media_id: media_id.into(),
            part: part.into(),
            rendition: rendition.into(),
        };
        // Invalid or oversized identity metadata falls back to exact sources.
        if [
            &identity.platform,
            &identity.media_id,
            &identity.part,
            &identity.rendition,
        ]
        .iter()
        .all(|value| !value.trim().is_empty() && value.len() <= 8192)
        {
            self.cache_identity = Some(identity);
        }
        self
    }

    pub(crate) fn with_equivalent_fallbacks(mut self) -> Self {
        self.equivalent_fallbacks = true;
        self
    }

    /// 备用地址不改变媒体类型、音轨或来源站点；空白与重复地址不占尝试预算。
    pub fn with_fallback_urls(mut self, urls: impl IntoIterator<Item = String>) -> Self {
        self.fallback_urls.clear();
        for url in urls {
            let url = url.trim();
            if url.is_empty()
                || url == self.url.trim()
                || self.fallback_urls.iter().any(|existing| existing == url)
            {
                continue;
            }
            self.fallback_urls.push(url.to_owned());
            if self.fallback_urls.len() == 2 {
                break;
            }
        }
        self
    }
}

/// 有媒体但没下载的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    DurationExceeded { duration: u64, maximum: u64 },
    NoPlayableStream,
}

impl SkipReason {
    pub fn message(&self) -> String {
        match self {
            Self::DurationExceeded { duration, maximum } => {
                format!("视频时长 {duration} 秒超过配置上限 {maximum} 秒，已跳过下载。")
            }
            Self::NoPlayableStream => "未获取到可用的音视频流，已跳过下载。".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DownloadCandidate, SkipReason};

    #[test]
    fn separate_audio_drives_mux() {
        let candidate =
            DownloadCandidate::video("https://cdn.example/v.m4s", "v.mp4", "https://e/");
        // 下载器按 `audio_url` 是否存在决定要不要走 FFmpeg 合并。
        assert!(candidate.audio_url.is_none());
        assert_eq!(
            candidate
                .with_audio("https://cdn.example/a.m4s")
                .audio_url
                .as_deref(),
            Some("https://cdn.example/a.m4s")
        );
    }

    #[test]
    fn skip_reason_messages_mention_the_limit() {
        let message = SkipReason::DurationExceeded {
            duration: 900,
            maximum: 480,
        }
        .message();
        assert!(message.contains("900"));
        assert!(message.contains("480"));
    }

    #[test]
    fn fallback_sources_are_bounded_unique_and_exclude_the_primary() {
        let candidate =
            DownloadCandidate::video("https://cdn.example/main.mp4", "v.mp4", "https://e/")
                .with_fallback_urls([
                    "  ".to_owned(),
                    "https://cdn.example/main.mp4".to_owned(),
                    " https://cdn.example/backup.mp4 ".to_owned(),
                    "https://cdn.example/backup.mp4".to_owned(),
                    "https://cdn.example/last.mp4".to_owned(),
                    "https://cdn.example/unused.mp4".to_owned(),
                ]);
        assert_eq!(
            candidate.fallback_urls,
            [
                "https://cdn.example/backup.mp4",
                "https://cdn.example/last.mp4",
            ]
        );
        assert!(
            DownloadCandidate::audio("https://cdn.example/song.mp3", "a.mp3", "https://e/")
                .fallback_urls
                .is_empty()
        );
    }
}
