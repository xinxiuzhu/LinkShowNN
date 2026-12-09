use crate::{
    download::{DownloadCandidate, SkipReason},
    resolver::{Card, MediaInfo, Platform, ResolvedContent},
};

/// HLS 是 AcFun 当前公开播放契约，不通过文件后缀猜测其他平台的下载类型。
#[derive(Debug, Clone)]
pub(super) struct AcFunContent {
    pub media: MediaInfo,
    pub douga_id: String,
    pub part: usize,
    pub video_id: String,
    pub cache_rendition: Option<String>,
    pub author_id: Option<String>,
    pub views: Option<u64>,
    pub likes: Option<u64>,
    pub comments: Option<u64>,
    pub favorites: Option<u64>,
    pub shares: Option<u64>,
    pub danmaku: Option<u64>,
}

impl ResolvedContent for AcFunContent {
    fn card(&self) -> Card {
        let card = self.media.card();
        let mut metadata = card.metadata().clone();
        if let Some(poster) = &mut metadata.poster {
            poster.content_id = Some(format!("ac{}", self.douga_id));
            poster.author_id = self.author_id.clone();
            poster.view_count = self.views;
            poster.like_count = self.likes;
            poster.comment_count = self.comments;
            poster.favorite_count = self.favorites;
            poster.share_count = self.shares;
            poster.danmaku_count = self.danmaku;
        }
        let stats = [
            self.views.map(|count| format!("播放 {count}")),
            self.likes.map(|count| format!("点赞 {count}")),
            self.comments.map(|count| format!("评论 {count}")),
            self.favorites.map(|count| format!("收藏 {count}")),
            self.shares.map(|count| format!("分享 {count}")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" / ");
        card.with_metadata(metadata).line(stats)
    }

    fn filter_text(&self) -> String {
        self.media.filter_text()
    }

    fn download_candidate(&self, maximum_duration: u64) -> Option<DownloadCandidate> {
        if maximum_duration > 0
            && self
                .media
                .video_duration_seconds
                .is_some_and(|duration| duration > maximum_duration)
        {
            return None;
        }
        let filename = if self.part > 1 {
            format!("acfun_ac{}_p{}.mp4", self.douga_id, self.part)
        } else {
            format!("acfun_ac{}.mp4", self.douga_id)
        };
        self.media.video_url.as_deref().map(|url| {
            let candidate = DownloadCandidate::hls(url, filename, Platform::AcFun.media_referer())
                .with_hls_duration_limit(maximum_duration)
                // state 只从已选中 representation 的 backupUrl 提取镜像。
                .with_fallback_urls(self.media.video_fallback_urls.clone())
                .with_equivalent_fallbacks();
            match &self.cache_rendition {
                Some(rendition) => candidate.with_cache_identity(
                    "acfun",
                    &self.douga_id,
                    &self.video_id,
                    rendition,
                ),
                None => candidate,
            }
        })
    }

    fn skip_reason(&self, maximum_duration: u64) -> Option<SkipReason> {
        self.media.skip_reason(maximum_duration)
    }
}
