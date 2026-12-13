//! Optional gallery statistics and comments, sharing poster media and row spacing.

use crate::render::{
    comments::{self, CommentLayout, Media, Palette},
    format::{compact_count, count_text},
    icons::{ICON_SIZE, StatKind, draw_stat_icon_with_color, statistics, uses_comment_stat},
    limits::WIDTH,
    text::{draw_text, ellipsize, text_width},
};
use crate::resolver::{Card, Platform};
use nuono_canvas::Canvas;
use std::collections::HashMap;

const MARGIN: u32 = 36;
const CONTENT_WIDTH: u32 = WIDTH - MARGIN * 2;
const SECTION_GAP: u32 = 32;
const STAT_HEIGHT: u32 = 60;
const LABELED_STAT_HEIGHT: u32 = 82;
const COUNT_HEIGHT: u32 = 28;

pub(super) struct Section {
    stats: Vec<(StatKind, String)>,
    stat_labels: bool,
    detail: Option<String>,
    media: Media,
}

pub(super) struct Layout {
    section: Section,
    stats_y: u32,
    count_y: u32,
    comments_y: u32,
    pub(super) comments: Vec<CommentLayout>,
    pub(super) end_y: u32,
}

impl Section {
    pub(super) fn prepare(card: &Card, assets: &HashMap<String, Vec<u8>>) -> Self {
        let poster = card.metadata().poster.as_ref();
        let platform = card.metadata().platform;
        let stat_labels = uses_comment_stat(platform);
        Self {
            stats: poster
                .map(|poster| statistics(poster, platform))
                .unwrap_or_default(),
            stat_labels,
            detail: poster.and_then(|poster| {
                if platform == Some(Platform::Twitter) {
                    poster
                        .view_count
                        .map(|count| format!("{}查看", compact_count(count)))
                } else if !stat_labels && poster.live.is_none() {
                    count_text(poster.comment_count, &poster.stats_display.comments)
                        .map(|count| format!("{count}评论"))
                } else {
                    None
                }
            }),
            media: Media::prepare(&card.metadata().comments, assets),
        }
    }

    fn stats_height(&self) -> u32 {
        if self.stats.is_empty() {
            0
        } else if self.stat_labels {
            LABELED_STAT_HEIGHT
        } else {
            STAT_HEIGHT
        }
    }

    fn counts_height(&self) -> u32 {
        self.stats_height()
            + if self.detail.is_some() {
                COUNT_HEIGHT
            } else {
                0
            }
    }

    fn minimum_height(&self, card: &Card) -> u32 {
        let comments_height = comments::minimum_height(&card.metadata().comments, &self.media);
        let height = self.counts_height() + comments_height;
        if height == 0 { 0 } else { SECTION_GAP + height }
    }

    /// Main gallery images retain their order and share remaining height; a
    /// bounded allowance keeps comment pictures visible when available.
    pub(super) fn reserved_height(&self, card: &Card) -> u32 {
        let picture_comments = card
            .metadata()
            .comments
            .iter()
            .take(3)
            .filter(|comment| !comment.pictures.is_empty())
            .count() as u32;
        self.minimum_height(card) + picture_comments * 220
    }

    pub(super) fn layout(self, card: &Card, after_images: u32, maximum_end: u32) -> Layout {
        let minimum = self.minimum_height(card);
        let stats_y = after_images + if minimum == 0 { 0 } else { SECTION_GAP };
        let count_y = stats_y + self.stats_height();
        let comments_y = stats_y + self.counts_height();
        let comments = comments::layout(
            &card.metadata().comments,
            &self.media,
            comments_y,
            maximum_end,
        );
        let end_y = comments
            .last()
            .map(|comment| comment.y + 36 + comment.body.height())
            .unwrap_or(comments_y);
        Layout {
            section: self,
            stats_y,
            count_y,
            comments_y,
            comments,
            end_y,
        }
    }
}

impl Layout {
    pub(super) fn draw(&self, canvas: &mut Canvas, assets: &HashMap<String, Vec<u8>>) {
        let palette = Palette::GALLERY;
        if !self.section.stats.is_empty() {
            let cell_width = CONTENT_WIDTH / self.section.stats.len() as u32;
            for (index, (kind, number)) in self.section.stats.iter().enumerate() {
                let number = ellipsize(number, 28.0, cell_width.saturating_sub(58));
                let total_width = ICON_SIZE + 12 + text_width(&number, 28.0).ceil() as u32;
                let x =
                    MARGIN + index as u32 * cell_width + cell_width.saturating_sub(total_width) / 2;
                draw_stat_icon_with_color(canvas, *kind, x, self.stats_y, palette.icon);
                draw_text(
                    canvas,
                    &number,
                    x + ICON_SIZE + 12,
                    self.stats_y + 3,
                    28.0,
                    palette.text,
                );
                if self.section.stat_labels {
                    let label = kind.label();
                    let label_x = MARGIN
                        + index as u32 * cell_width
                        + cell_width.saturating_sub(text_width(label, 17.0).ceil() as u32) / 2;
                    draw_text(
                        canvas,
                        label,
                        label_x,
                        self.stats_y + ICON_SIZE + 7,
                        17.0,
                        palette.secondary,
                    );
                }
            }
        }
        if let Some(detail) = &self.section.detail {
            draw_text(
                canvas,
                detail,
                MARGIN,
                self.count_y,
                17.0,
                palette.secondary,
            );
        }
        comments::draw(
            canvas,
            assets,
            &self.comments,
            &self.section.media,
            self.comments_y,
            palette,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolver::{CardPoster, card::CardMetadata};

    #[test]
    fn twitter_post_labels_views_replies_and_reposts() {
        let card = Card::new().with_metadata(CardMetadata {
            platform: Some(Platform::Twitter),
            poster: Some(CardPoster {
                view_count: Some(6_681),
                like_count: Some(383),
                comment_count: Some(13),
                favorite_count: Some(38),
                share_count: Some(42),
                ..Default::default()
            }),
            ..Default::default()
        });
        let section = Section::prepare(&card, &HashMap::new());
        assert_eq!(section.detail.as_deref(), Some("6,681查看"));
        assert_eq!(
            section
                .stats
                .iter()
                .map(|(kind, count)| (kind.label(), count.as_str()))
                .collect::<Vec<_>>(),
            [
                ("点赞", "383"),
                ("回复", "13"),
                ("收藏", "38"),
                ("转发", "42")
            ]
        );
    }

    #[test]
    fn douyin_gallery_has_one_comment_stat_and_reserves_label_height() {
        let card = Card::new().with_metadata(CardMetadata {
            platform: Some(Platform::Douyin),
            poster: Some(CardPoster {
                like_count: Some(123),
                comment_count: Some(0),
                favorite_count: Some(789),
                share_count: Some(10),
                ..Default::default()
            }),
            ..Default::default()
        });
        let assets = HashMap::new();
        let section = Section::prepare(&card, &assets);
        assert_eq!(
            section.stats,
            [
                (StatKind::Like, "123".into()),
                (StatKind::Comment, "0".into()),
                (StatKind::Favorite, "789".into()),
                (StatKind::Share, "10".into()),
            ]
        );
        assert!(section.detail.is_none());
        assert_eq!(section.counts_height(), LABELED_STAT_HEIGHT);
        let plan = section.layout(&card, 1000, 2400);
        assert_eq!(plan.stats_y, 1000 + SECTION_GAP);
        assert_eq!(plan.comments_y, plan.stats_y + LABELED_STAT_HEIGHT);
        assert_eq!(plan.end_y, plan.comments_y);
        let mut canvas = Canvas::new(WIDTH, plan.end_y, nuono_canvas::Color::WHITE).unwrap();
        plan.draw(&mut canvas, &assets);
        let label_y = plan.stats_y + ICON_SIZE + 7;
        let rgba = canvas.to_rgba8();
        assert!((label_y..label_y + 24).any(|y| {
            (0..WIDTH).any(|x| {
                let idx = (y as usize * WIDTH as usize + x as usize) * 4;
                rgba[idx] != 255 || rgba[idx + 1] != 255 || rgba[idx + 2] != 255
            })
        }));
    }

    #[test]
    fn no_statistics_reserve_no_label_height() {
        let card = Card::new().with_metadata(CardMetadata {
            platform: Some(Platform::Douyin),
            poster: Some(CardPoster::default()),
            ..Default::default()
        });
        let section = Section::prepare(&card, &HashMap::new());
        assert_eq!(section.counts_height(), 0);
        assert_eq!(section.reserved_height(&card), 0);
        let plan = section.layout(&card, 100, 2400);
        assert_eq!(plan.end_y, 100);
    }

    #[test]
    fn acfun_gallery_comments_have_one_labeled_cell_and_no_coin_or_duplicate_count() {
        let card = Card::new().with_metadata(CardMetadata {
            platform: Some(Platform::AcFun),
            poster: Some(CardPoster {
                comment_count: Some(0),
                coin_count: Some(999),
                ..Default::default()
            }),
            ..Default::default()
        });
        let section = Section::prepare(&card, &HashMap::new());
        assert_eq!(section.stats, [(StatKind::Comment, "0".into())]);
        assert!(section.stat_labels);
        assert!(section.detail.is_none());
        assert_eq!(section.counts_height(), LABELED_STAT_HEIGHT);
    }
}
