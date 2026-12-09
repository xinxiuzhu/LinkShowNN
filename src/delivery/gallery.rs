//! 原图投递计划。图片字节由上游有界抓取，再经 SDK 编码；此处只负责发消息。

use anyhow::{Result, ensure};
use nuono_plugin::{MessageSegment, SendableMessage};

use crate::resolver::{Card, Platform};

/// 图集消息最多包含八张原图；获取和发送都应使用这个上限。
pub(crate) const MAX_GALLERY_IMAGES: usize = 8;
const MAX_TEXT_CHARS: usize = 4000;

pub(super) fn statistics_text(card: &Card) -> Option<String> {
    let metadata = card.metadata();
    let poster = metadata.poster.as_ref()?;
    let display = &poster.stats_display;
    let twitter = metadata.platform == Some(Platform::Twitter);
    let counts = [
        (
            "查看",
            twitter.then_some(poster.view_count).flatten(),
            &None,
        ),
        ("点赞", poster.like_count, &display.likes),
        (
            if twitter { "回复" } else { "评论" },
            poster.comment_count,
            &display.comments,
        ),
        ("收藏", poster.favorite_count, &display.favorites),
        (
            if twitter { "转发" } else { "分享" },
            poster.share_count,
            &display.shares,
        ),
    ]
    .into_iter()
    .filter_map(|(label, exact, shown)| {
        let count = exact
            .map(|count| count.to_string())
            .or_else(|| shown.clone())?;
        Some(format!("{label} {}", clip_text(&count, 40)))
    })
    .collect::<Vec<_>>();
    (!counts.is_empty()).then(|| counts.join(" · "))
}

/// 图集使用文字和原图，不附作品来源链接，也不把头像、封面或评论配图加入原图预算。
pub(crate) fn gallery_text(card: &Card) -> String {
    let metadata = card.metadata();
    let body = card.body_text();
    let body = body
        .lines()
        .filter(|line| {
            [
                metadata.source_url.as_deref(),
                metadata.original_url.as_deref(),
            ]
            .into_iter()
            .flatten()
            .all(|source| line.trim() != source.trim())
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut paragraphs = vec![clip_text(&body, 1800)];
    let mut author = Vec::new();
    if let Some(name) = metadata
        .author
        .as_deref()
        .filter(|name| !name.trim().is_empty())
    {
        author.push(format!("作者：{}", clip_text(name, 128)));
    }
    if let Some(published) = metadata.published_at.and_then(|timestamp| {
        let date = chrono::DateTime::<chrono::Utc>::from_timestamp(timestamp, 0)?;
        let timezone = chrono::FixedOffset::east_opt(8 * 60 * 60)?;
        Some(
            date.with_timezone(&timezone)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string(),
        )
    }) {
        author.push(format!("发布时间：{published}"));
    }
    if !author.is_empty() {
        paragraphs.push(author.join("\n"));
    }
    if let Some(stats) = statistics_text(card) {
        paragraphs.push(stats);
    }
    let public = &metadata.public_details;
    let mut public_lines = Vec::new();
    for (label, value) in [
        ("粉丝", &public.author_followers_display),
        ("获赞", &public.author_likes_display),
        ("大家都在搜", &public.suggested_search),
    ] {
        if let Some(value) = value.as_deref().filter(|value| !value.trim().is_empty()) {
            public_lines.push(format!("{label}：{}", clip_text(value, 120)));
        }
    }
    if !public_lines.is_empty() {
        paragraphs.push(public_lines.join("\n"));
    }
    let mut comments = metadata.comments.iter().collect::<Vec<_>>();
    comments.retain(|comment| !comment.text.trim().is_empty() || !comment.pictures.is_empty());
    comments.sort_by_key(|comment| std::cmp::Reverse(comment.like_count));
    for comment in comments.into_iter().take(3) {
        let name = if comment.author.trim().is_empty() {
            "评论者".to_owned()
        } else {
            clip_text(&comment.author, 64)
        };
        let likes = comment
            .like_count_display
            .as_deref()
            .map(|count| clip_text(count, 40))
            .unwrap_or_else(|| comment.like_count.to_string());
        let mut body = clip_text(&comment.text, 480);
        if !comment.pictures.is_empty() {
            if !body.is_empty() {
                body.push(' ');
            }
            body.push_str(&format!("[含 {} 张配图]", comment.pictures.len()));
        }
        paragraphs.push(format!("{name}（赞 {likes}）：\n{body}"));
    }
    let body = paragraphs
        .into_iter()
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    clip_text(&body, MAX_TEXT_CHARS)
}

/// 没有可发送的原图时保留作品信息，并为提示预留文字预算。
pub(crate) fn gallery_unavailable_text(card: &Card) -> String {
    text_with_notice(
        &gallery_text(card),
        "图集图片获取失败，本次仅发送作品信息。",
    )
}

fn text_with_notice(body: &str, notice: &str) -> String {
    let budget = MAX_TEXT_CHARS.saturating_sub(notice.chars().count() + 2);
    [clip_text(body.trim(), budget), notice.to_owned()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn clip_text(text: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    let mut chars = text.chars();
    let mut result: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        result.pop();
        result.push('…');
    }
    result
}

pub(crate) struct GalleryDelivery {
    text: String,
    images: Vec<MessageSegment>,
    total: usize,
}

#[cfg(test)]
mod tests;

impl GalleryDelivery {
    /// `images` 必须来自 `ImageSource::bytes(...).into_segment()`，保持作品原顺序。
    /// `total` 是原作品的图片数，不能用成功获取的数量改变合并转发阈值。
    pub(crate) fn new(text: String, images: Vec<MessageSegment>, total: usize) -> Result<Self> {
        ensure!(!images.is_empty(), "图集没有可发送的原图");
        ensure!(images.len() <= MAX_GALLERY_IMAGES, "图集图片超过发送上限");
        ensure!(total >= images.len(), "图集原始数量小于已获取数量");
        ensure!(
            images.iter().all(|image| matches!(image,
                MessageSegment::Image { file, url: None }
                    if file.starts_with("base64://") && file.len() > "base64://".len()
                        && file.len() <= "base64://".len()
                            + nuono_plugin::media::MAX_IMAGE_BYTES.div_ceil(3) * 4
            )),
            "图集图片必须先获取字节，再使用 SDK 图片编码"
        );
        Ok(Self {
            text,
            images,
            total,
        })
    }

    pub(super) fn uses_forward(&self) -> bool {
        self.total > 3
    }

    pub(super) fn into_direct(self, unsupported_forward: bool) -> SendableMessage {
        let text = self.message_text(unsupported_forward);
        let mut segments = Vec::with_capacity(self.images.len() + 1);
        if !text.is_empty() {
            segments.push(MessageSegment::text(text));
        }
        segments.extend(self.images);
        segments.into()
    }

    pub(super) fn into_nodes(self, name: &str, bot_id: &str) -> Vec<serde_json::Value> {
        let text = self.message_text(false);
        let mut contents = Vec::with_capacity(self.images.len() + 1);
        if !text.is_empty() {
            contents.push(vec![MessageSegment::text(text)]);
        }
        contents.extend(self.images.into_iter().map(|image| vec![image]));
        contents
            .into_iter()
            .map(|content| {
                // The SDK node encoder recursively preserves image wire segments.
                // Its optional numeric uin cannot preserve an exact string identity;
                // insert the actual routed bot ID without a lossy numeric conversion.
                let mut node = MessageSegment::node(content).to_json();
                node["data"]["name"] = serde_json::json!(name);
                node["data"]["uin"] = serde_json::json!(bot_id);
                node
            })
            .collect()
    }

    fn message_text(&self, unsupported_forward: bool) -> String {
        let Some(notice) = self.notice(unsupported_forward) else {
            return clip_text(&self.text, MAX_TEXT_CHARS);
        };
        // Reserve notices so long titles/comments cannot hide omissions or delivery fallback.
        text_with_notice(&self.text, &notice)
    }

    fn notice(&self, unsupported_forward: bool) -> Option<String> {
        let mut lines = Vec::new();
        if unsupported_forward {
            lines.push(format!(
                "当前平台不支持合并转发，发送 {} 张图片。",
                self.images.len()
            ));
        }
        if self.total > MAX_GALLERY_IMAGES {
            lines.push(format!(
                "图集共 {} 张，最多展示前 {} 张。",
                self.total, MAX_GALLERY_IMAGES
            ));
        }
        if self.images.len() < self.total.min(MAX_GALLERY_IMAGES) {
            lines.push("部分图片获取失败，仅展示已获取的图片。".to_owned());
        }
        if lines.is_empty() {
            return None;
        }
        Some(lines.join("\n"))
    }
}
