//! 海报与图集布局共用的内嵌统计 SVG 图标，基于 `nuono-canvas` 光栅化与着染。

pub(super) const ICON_SIZE: u32 = 42;
const COMMENT_LIKE_SIZE: u32 = 16;
const ICON: [u8; 3] = [180, 183, 190];

use std::sync::LazyLock;

use nuono_canvas::{Canvas, Color, SvgIcon};

use crate::resolver::{CardPoster, Platform};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StatKind {
    Like,
    Coin,
    Favorite,
    Share,
    Repost,
    Comment,
    Reply,
}

impl StatKind {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Like => "点赞",
            Self::Coin => "投币",
            Self::Favorite => "收藏",
            Self::Share => "分享",
            Self::Repost => "转发",
            Self::Comment => "评论",
            Self::Reply => "回复",
        }
    }
}

const LIKE_SVG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/icons/bilibili/like.svg"
));

// 内嵌可信 SVG 仅解析一次，按可见边界居中归一化，绘制时再按主题色单色着染。
static STAT_ICONS: LazyLock<[SvgIcon; 5]> = LazyLock::new(|| {
    [
        LIKE_SVG,
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/assets/icons/bilibili/coin.svg"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/assets/icons/bilibili/star.svg"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/assets/icons/bilibili/share.svg"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/assets/icons/common/comment.svg"
        ))
        .as_slice(),
    ]
    .map(|svg| {
        SvgIcon::from_bytes_padded(svg, ICON_SIZE, ICON_SIZE, 1.0)
            .expect("内嵌统计 SVG 图标必须有效")
    })
});

pub(super) static COMMENT_LIKE_ICON: LazyLock<SvgIcon> = LazyLock::new(|| {
    SvgIcon::from_bytes_padded(LIKE_SVG, COMMENT_LIKE_SIZE, COMMENT_LIKE_SIZE, 0.5)
        .expect("内嵌评论点赞 SVG 图标必须有效")
});

pub(super) fn draw_stat_icon(canvas: &mut Canvas, kind: StatKind, x: u32, y: u32) {
    draw_stat_icon_with_color(canvas, kind, x, y, ICON);
}

pub(super) fn draw_stat_icon_with_color(
    canvas: &mut Canvas,
    kind: StatKind,
    x: u32,
    y: u32,
    color: [u8; 3],
) {
    let index = match kind {
        StatKind::Like => 0,
        StatKind::Coin => 1,
        StatKind::Favorite => 2,
        StatKind::Share | StatKind::Repost => 3,
        StatKind::Comment | StatKind::Reply => 4,
    };
    canvas.paste_svg_tinted(&STAT_ICONS[index], x as i32, y as i32, Color::from(color));
}

/// 未知统计项不显示；已格式化的公开文本保留原样。
pub(super) fn uses_comment_stat(platform: Option<Platform>) -> bool {
    matches!(
        platform,
        Some(Platform::AcFun | Platform::Douyin | Platform::Xiaohongshu | Platform::Twitter)
    )
}

pub(super) fn statistics(
    poster: &CardPoster,
    platform: Option<Platform>,
) -> Vec<(StatKind, String)> {
    use crate::render::format::{compact_count, count_text};
    if poster.live.is_some() {
        return Vec::new();
    }
    let twitter = platform == Some(Platform::Twitter);
    let second = if uses_comment_stat(platform) {
        (
            if twitter {
                StatKind::Reply
            } else {
                StatKind::Comment
            },
            count_text(poster.comment_count, &poster.stats_display.comments),
        )
    } else {
        (StatKind::Coin, poster.coin_count.map(compact_count))
    };
    [
        (
            StatKind::Like,
            count_text(poster.like_count, &poster.stats_display.likes),
        ),
        second,
        (
            StatKind::Favorite,
            count_text(poster.favorite_count, &poster.stats_display.favorites),
        ),
        (
            if twitter {
                StatKind::Repost
            } else {
                StatKind::Share
            },
            count_text(poster.share_count, &poster.stats_display.shares),
        ),
    ]
    .into_iter()
    .filter_map(|(kind, count)| count.map(|count| (kind, count)))
    .collect()
}
