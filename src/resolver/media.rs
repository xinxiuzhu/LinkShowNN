//! 分享页类内容的共用形态。
//!
//! 抖音、快手、小红书、Twitter、库街区、QQ 频道都是「标题 + 简介 + 图集 +
//! 可选单条音视频」，共用一个结构是合理的；B 站那种带 DASH 分流和分 P 的形态
//! 不套进来，它在自己的平台模块里另立类型。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Card, CardMetadata, CardPoster, Platform, ResolvedContent};
use crate::download::model::CacheIdentity;
use crate::download::{DownloadCandidate, SkipReason};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MediaInfo {
    pub title: Option<String>,
    pub description: Option<String>,
    pub cover_url: Option<String>,
    pub video_url: Option<String>,
    /// 同一作品的视频备用源，按平台顺序尝试，不包含图集音轨。
    #[serde(default)]
    pub video_fallback_urls: Vec<String>,
    /// 首选视频源的已验证作品/分片/实际流身份；备用源不得沿用此身份。
    #[serde(default)]
    pub video_cache_identity: Option<CacheIdentity>,
    pub audio_url: Option<String>,
    pub images: Vec<String>,
    pub author: Option<String>,
    #[serde(default)]
    pub avatar_url: Option<String>,
    /// Unix 秒；平台返回毫秒时在对应 mapper 转换。
    #[serde(default)]
    pub published_at: Option<i64>,
    /// 即使暂时取不到播放地址，视频作品也可以生成封面海报。
    #[serde(default)]
    pub is_video: bool,
    /// 已知视频时长，单位秒；平台 mapper 负责转换，不把歌曲或图集音轨时长放在这里。
    #[serde(default)]
    pub video_duration_seconds: Option<u64>,
    #[serde(default)]
    pub video_quality: Option<String>,
    #[serde(default)]
    pub quality_notice: Option<String>,
    pub source_url: String,
    /// 解析出该媒体的平台，下载阶段据此决定 CDN Referer。
    pub platform: Platform,
    pub raw: Value,
}

impl MediaInfo {
    fn exceeded_video_duration(&self, maximum_duration: u64) -> Option<u64> {
        self.video_duration_seconds.filter(|duration| {
            (self.is_video || self.video_url.is_some())
                && maximum_duration > 0
                && *duration > maximum_duration
        })
    }
}

impl ResolvedContent for MediaInfo {
    fn card(&self) -> Card {
        let description = self
            .description
            .as_deref()
            .filter(|text| {
                self.title
                    .as_deref()
                    .is_none_or(|title| title.trim() != text.trim())
            })
            .map(str::to_string);
        let title = self
            .title
            .clone()
            .unwrap_or_else(|| "链接解析结果".to_string());
        let is_song = matches!(self.platform, Platform::Ncm | Platform::QqMusic);
        let cover_url = (self.is_video || self.video_url.is_some() || is_song)
            .then(|| self.cover_url.clone().filter(|url| !url.trim().is_empty()))
            .flatten();
        let video_cover_url = (self.is_video || self.video_url.is_some())
            .then(|| cover_url.clone())
            .flatten();
        // 图集仍按多图布局完整显示，不因同时含视频标志而只留下封面。
        let has_only_cover = self
            .images
            .iter()
            .all(|url| Some(url.as_str()) == cover_url.as_deref());
        let has_quality_details = self.video_quality.is_some() || self.quality_notice.is_some();
        let poster = ((cover_url.is_some() || self.is_video && has_quality_details)
            && has_only_cover)
            .then(|| CardPoster {
                cover_url,
                title: title.clone(),
                description: description.clone(),
                video_quality: self.video_quality.clone(),
                quality_notice: self.quality_notice.clone(),
                ..Default::default()
            });
        let gallery = !self.images.is_empty() && (!(self.is_video || is_song) || !has_only_cover);
        let card = Card::new()
            .with_metadata(CardMetadata {
                platform: Some(self.platform),
                author: self.author.clone(),
                avatar_url: self.avatar_url.clone(),
                published_at: self.published_at,
                source_url: (!self.source_url.is_empty()).then(|| self.source_url.clone()),
                original_url: None,
                video_cover_url,
                poster,
                comments: Vec::new(),
                gallery,
                public_details: Default::default(),
            })
            .line(title)
            .line_opt(description)
            .line(self.source_url.clone());

        // 图集仅投递其原图，不把独立 API 封面算进三张/八张规则。
        let cover = (!gallery)
            .then(|| self.cover_url.clone())
            .flatten()
            .filter(|url| !self.images.iter().any(|image| image == url));
        // Card 保留完整内容，渲染/投递层按各自预算截断并说明省略部分。
        card.image_opt(cover).images(self.images.iter().cloned())
    }

    fn filter_text(&self) -> String {
        format!(
            "{}\n{}",
            self.title.clone().unwrap_or_default(),
            self.description.clone().unwrap_or_default()
        )
    }

    fn download_candidate(&self, maximum_duration: u64) -> Option<DownloadCandidate> {
        if self.exceeded_video_duration(maximum_duration).is_some() {
            return None;
        }
        let referer = self.platform.media_referer();
        if let Some(url) = self
            .video_url
            .as_deref()
            .filter(|url| !url.trim().is_empty())
        {
            let mut candidate = DownloadCandidate::video(url, "linkshownn_video.mp4", referer)
                .with_fallback_urls(self.video_fallback_urls.clone());
            if let Some(identity) = &self.video_cache_identity {
                candidate = candidate.with_cache_identity(
                    identity.platform.clone(),
                    identity.media_id.clone(),
                    identity.part.clone(),
                    identity.rendition.clone(),
                );
            }
            return Some(candidate);
        }
        self.audio_url
            .as_deref()
            .filter(|url| !url.trim().is_empty())
            .map(|url| DownloadCandidate::audio(url, "linkshownn_audio.mp3", referer))
    }

    fn skip_reason(&self, maximum_duration: u64) -> Option<SkipReason> {
        if self.download_candidate(maximum_duration).is_some() {
            return None;
        }
        if let Some(duration) = self.exceeded_video_duration(maximum_duration) {
            return Some(SkipReason::DurationExceeded {
                duration,
                maximum: maximum_duration,
            });
        }
        // 普通文章和原图集没有独立音视频，不因缺少播放流而额外提示。
        (self.is_video
            || self.video_url.is_some()
            || self.audio_url.is_some()
            || matches!(self.platform, Platform::Ncm | Platform::QqMusic))
        .then_some(SkipReason::NoPlayableStream)
    }
}

#[cfg(test)]
mod tests {
    use super::MediaInfo;
    use crate::download::model::{MediaKind, SkipReason};
    use crate::resolver::{Platform, ResolvedContent};

    #[test]
    fn verified_video_identity_reaches_candidate_without_affecting_audio() {
        let identity = crate::download::model::CacheIdentity {
            platform: "douyin".into(),
            media_id: "123".into(),
            part: "clip-2".into(),
            rendition: "verified-stream-version".into(),
        };
        let media = MediaInfo {
            video_url: Some("https://cdn.example/video.mp4".into()),
            platform: Platform::Douyin,
            video_cache_identity: Some(identity.clone()),
            ..Default::default()
        };
        assert_eq!(
            media.download_candidate(0).unwrap(),
            crate::download::DownloadCandidate::video(
                "https://cdn.example/video.mp4",
                "linkshownn_video.mp4",
                Platform::Douyin.media_referer()
            )
            .with_cache_identity(
                identity.platform,
                identity.media_id,
                identity.part,
                identity.rendition
            )
        );
        let audio = MediaInfo {
            video_url: None,
            audio_url: Some("https://cdn.example/audio.mp3".into()),
            ..media
        };
        assert_eq!(
            audio.download_candidate(0).unwrap(),
            crate::download::DownloadCandidate::audio(
                "https://cdn.example/audio.mp3",
                "linkshownn_audio.mp3",
                Platform::Douyin.media_referer()
            )
        );
    }

    #[test]
    fn platform_video_backups_reach_the_download_candidate() {
        let media = MediaInfo {
            video_url: Some("https://www.iesdouyin.com/aweme/v1/play/?video_id=real".into()),
            video_fallback_urls: vec![
                "https://v26.douyinvod.com/first.mp4".into(),
                "https://v26.douyinvod.com/second.mp4".into(),
            ],
            cover_url: Some("https://p3.douyinpic.com/cover.jpeg".into()),
            platform: Platform::Douyin,
            ..Default::default()
        };
        let candidate = media.download_candidate(0).unwrap();
        assert_eq!(candidate.url, media.video_url.unwrap());
        assert_eq!(candidate.fallback_urls, media.video_fallback_urls);
        assert_eq!(candidate.kind, MediaKind::Video);
    }

    #[test]
    fn card_falls_back_to_placeholder_title_and_keeps_source() {
        let media = MediaInfo {
            source_url: "https://www.xiaohongshu.com/explore/1".into(),
            platform: Platform::Xiaohongshu,
            ..MediaInfo::default()
        };
        let text = media.card().text();
        assert!(text.starts_with("链接解析结果"));
        assert!(text.contains("https://www.xiaohongshu.com/explore/1"));
    }

    #[test]
    fn cover_is_not_duplicated_when_already_in_gallery() {
        let media = MediaInfo {
            cover_url: Some("https://cdn.example/1.jpg".into()),
            images: vec![
                "https://cdn.example/1.jpg".into(),
                "https://cdn.example/2.jpg".into(),
            ],
            ..MediaInfo::default()
        };
        assert_eq!(
            media.card().image_urls().collect::<Vec<_>>(),
            ["https://cdn.example/1.jpg", "https://cdn.example/2.jpg"]
        );
    }

    #[test]
    fn gallery_uses_original_images_without_prepending_a_separate_cover() {
        let media = MediaInfo {
            cover_url: Some("https://cdn.example/cover.jpg".into()),
            images: (1..=3)
                .map(|i| format!("https://cdn.example/{i}.jpg"))
                .collect(),
            ..Default::default()
        };
        let card = media.card();
        assert!(card.is_gallery());
        assert_eq!(card.image_urls().collect::<Vec<_>>(), media.images);
    }

    #[test]
    fn video_wins_over_audio_and_carries_platform_referer() {
        let media = MediaInfo {
            video_url: Some("https://cdn.example/v.mp4".into()),
            audio_url: Some("https://cdn.example/a.mp3".into()),
            platform: Platform::Douyin,
            ..MediaInfo::default()
        };
        let candidate = media.download_candidate(0).unwrap();
        assert_eq!(candidate.kind, MediaKind::Video);
        assert_eq!(candidate.referer, Platform::Douyin.media_referer());
    }

    #[test]
    fn audio_only_media_produces_audio_candidate() {
        let media = MediaInfo {
            audio_url: Some("https://cdn.example/a.mp3".into()),
            platform: Platform::Ncm,
            ..MediaInfo::default()
        };
        assert_eq!(media.download_candidate(0).unwrap().kind, MediaKind::Audio);
    }

    #[test]
    fn known_video_duration_is_limited_with_an_explicit_reason() {
        let media = MediaInfo {
            is_video: true,
            video_duration_seconds: Some(481),
            video_url: Some("https://cdn.example/v.mp4".into()),
            ..Default::default()
        };
        assert!(media.download_candidate(480).is_none());
        assert_eq!(
            media.skip_reason(480),
            Some(SkipReason::DurationExceeded {
                duration: 481,
                maximum: 480,
            })
        );
        for maximum in [0, 481, 600] {
            assert!(media.download_candidate(maximum).is_some());
            assert!(media.skip_reason(maximum).is_none());
        }
        let unknown = MediaInfo {
            video_duration_seconds: None,
            ..media
        };
        assert!(unknown.download_candidate(1).is_some());
        assert!(unknown.skip_reason(1).is_none());
    }

    #[test]
    fn missing_streams_are_explained_only_for_audio_or_video_content() {
        let video = MediaInfo {
            is_video: true,
            video_duration_seconds: Some(900),
            ..Default::default()
        };
        assert_eq!(
            video.skip_reason(480),
            Some(SkipReason::DurationExceeded {
                duration: 900,
                maximum: 480,
            })
        );
        assert_eq!(video.skip_reason(0), Some(SkipReason::NoPlayableStream));
        assert_eq!(
            MediaInfo {
                video_url: Some(" ".into()),
                ..Default::default()
            }
            .skip_reason(0),
            Some(SkipReason::NoPlayableStream)
        );
        for media in [
            MediaInfo::default(),
            MediaInfo {
                images: vec!["https://cdn.example/image.jpg".into()],
                ..Default::default()
            },
        ] {
            assert!(media.download_candidate(480).is_none());
            assert!(media.skip_reason(480).is_none());
        }
        let song = MediaInfo {
            platform: Platform::Ncm,
            audio_url: Some("https://cdn.example/song.mp3".into()),
            video_duration_seconds: Some(900),
            ..Default::default()
        };
        assert!(song.download_candidate(480).is_some());
        assert!(song.skip_reason(480).is_none());
        assert_eq!(
            MediaInfo {
                audio_url: None,
                ..song
            }
            .skip_reason(480),
            Some(SkipReason::NoPlayableStream)
        );
    }

    #[test]
    fn referer_follows_platform_not_share_page_host() {
        // 抖音分享页 host 是 iesdouyin.com，但 CDN 只接受主站 Referer。
        let media = MediaInfo {
            video_url: Some("https://v26-web.douyinvod.com/clip.mp4".into()),
            source_url: "https://www.iesdouyin.com/share/video/7676025808796152186/".into(),
            platform: Platform::Douyin,
            ..MediaInfo::default()
        };
        assert_eq!(
            media.download_candidate(0).unwrap().referer,
            "https://www.douyin.com/"
        );
    }

    #[test]
    fn video_card_keeps_cover_for_rendering_when_downloadable() {
        let media = MediaInfo {
            video_url: Some("https://cdn.example/v.mp4".into()),
            cover_url: Some("https://cdn.example/c.jpg".into()),
            platform: Platform::Douyin,
            ..MediaInfo::default()
        };
        let candidate = media.download_candidate(0).unwrap();
        assert_eq!(candidate.url, "https://cdn.example/v.mp4");
        assert_eq!(
            media.card().metadata().video_cover_url.as_deref(),
            Some("https://cdn.example/c.jpg")
        );
    }

    #[test]
    fn video_card_keeps_metadata_without_a_downloadable_stream() {
        let media = MediaInfo {
            title: Some("作品".into()),
            description: Some("作品".into()),
            author: Some("作者".into()),
            avatar_url: Some("https://cdn.example/avatar.jpg".into()),
            published_at: Some(1_700_000_000),
            is_video: true,
            cover_url: Some("https://cdn.example/cover.jpg".into()),
            source_url: "https://www.douyin.com/video/1".into(),
            platform: Platform::Douyin,
            ..MediaInfo::default()
        };
        let card = media.card();
        assert_eq!(card.metadata().author.as_deref(), Some("作者"));
        assert_eq!(card.metadata().published_at, Some(1_700_000_000));
        assert_eq!(card.metadata().video_cover_url, media.cover_url);
        let poster = card.metadata().poster.as_ref().unwrap();
        assert_eq!(poster.title, "作品");
        assert!(poster.description.is_none());
        assert!(poster.like_count.is_none());
        assert_eq!(card.body_text(), "作品");
        assert!(card.text().contains(&media.source_url));
        assert!(media.download_candidate(0).is_none());
    }

    #[test]
    fn gallery_and_audio_covers_are_not_marked_as_video() {
        let media = MediaInfo {
            cover_url: Some("https://cdn.example/cover.jpg".into()),
            audio_url: Some("https://cdn.example/audio.mp3".into()),
            ..MediaInfo::default()
        };
        assert!(media.card().metadata().video_cover_url.is_none());
        assert!(media.card().metadata().poster.is_none());
        let video = MediaInfo {
            video_url: Some("https://cdn.example/video.mp4".into()),
            ..media
        };
        assert!(video.card().metadata().video_cover_url.is_some());
        assert!(video.card().metadata().poster.is_some());
    }

    #[test]
    fn song_without_a_cover_or_with_extra_pictures_keeps_its_fallback_layout() {
        for platform in [Platform::Ncm, Platform::QqMusic] {
            let song = MediaInfo {
                title: Some("歌曲".into()),
                platform,
                ..Default::default()
            };
            let card = song.card();
            assert!(card.metadata().poster.is_none());
            assert!(!card.is_gallery());
            assert_eq!(card.body_text(), "歌曲");

            let gallery = MediaInfo {
                cover_url: Some("https://cdn.example/cover.jpg".into()),
                images: vec!["https://cdn.example/picture.jpg".into()],
                ..song
            };
            let card = gallery.card();
            assert!(card.metadata().poster.is_none());
            assert!(card.is_gallery());
            assert_eq!(card.image_urls().collect::<Vec<_>>(), gallery.images);
        }
    }

    #[test]
    fn video_without_cover_and_galleries_keep_their_existing_layout() {
        let video = MediaInfo {
            is_video: true,
            ..MediaInfo::default()
        };
        assert!(video.card().metadata().poster.is_none());
        let gallery = MediaInfo {
            is_video: true,
            cover_url: Some("https://cdn.example/cover.jpg".into()),
            images: vec!["https://cdn.example/gallery.jpg".into()],
            ..MediaInfo::default()
        };
        assert!(gallery.card().metadata().poster.is_none());
        assert_eq!(gallery.card().image_urls().count(), 1);
        assert!(gallery.card().is_gallery());
    }

    #[test]
    fn video_cover_repeated_in_image_list_still_uses_poster() {
        let cover = "https://cdn.example/cover.jpg";
        let video = MediaInfo {
            title: Some("小红书视频".into()),
            is_video: true,
            cover_url: Some(cover.into()),
            images: vec![cover.into()],
            platform: Platform::Xiaohongshu,
            ..MediaInfo::default()
        };
        let card = video.card();
        assert!(!card.is_gallery());
        assert_eq!(card.metadata().poster.as_ref().unwrap().title, "小红书视频");
        assert_eq!(card.image_urls().collect::<Vec<_>>(), [cover]);
        let repeated = MediaInfo {
            images: vec![cover.into(), cover.into()],
            ..video
        }
        .card();
        assert!(!repeated.is_gallery());
    }

    #[test]
    fn card_preserves_long_description_and_twenty_images_for_rendering() {
        let description = format!("{}末尾正文", "长简介".repeat(800));
        let images: Vec<_> = (0..20)
            .map(|index| format!("https://cdn.example/{index}.jpg"))
            .collect();
        let media = MediaInfo {
            title: Some("完整图文".into()),
            description: Some(description.clone()),
            cover_url: images.first().cloned(),
            images: images.clone(),
            source_url: "https://www.xiaohongshu.com/explore/1".into(),
            platform: Platform::Xiaohongshu,
            ..MediaInfo::default()
        };
        let card = media.card();
        assert_eq!(card.body_text(), format!("完整图文\n{description}"));
        assert_eq!(card.image_urls().collect::<Vec<_>>(), images);
        assert_eq!(media.filter_text(), format!("完整图文\n{description}"));
    }
}
