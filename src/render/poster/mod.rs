//! Media cover posters with a blurred background, metadata and rich comments.

mod layout;
#[cfg(test)]
mod tests;

#[cfg(test)]
use crate::render::comments::{
    COMMENT_AVATAR, COMMENT_LEADING, COMMENT_LIKE_SIZE, COMMENT_TEXT_WIDTH,
};
use crate::render::{
    comments::{self, MARGIN},
    drawing::{WHITE, circle, draw_play_button},
    icons::{ICON_SIZE, draw_stat_icon},
    image::{decode, image_info, rounded_card, thumbnail_exact},
    limits::{MAX_AVATAR_PIXELS, WIDTH},
    link_qr::{LABEL, Theme},
    text::{BOLD, avatar_initial, draw as draw_font, draw_text, ellipsize, text_width},
};
use crate::resolver::Card;
use anyhow::{Context, Result};
use layout::{PosterLayout, layout_with_media};
use nuono_canvas::{
    Canvas, Color, FitMode, Image, LinearGradient, Point, Radius, Rect, ResizeFilter,
};
use std::collections::HashMap;

const TEXT_WIDTH: u32 = WIDTH - MARGIN * 2;
const TITLE_SIZE: f32 = 44.0;
const TITLE_LEADING: u32 = 58;
const DETAIL_SIZE: f32 = 17.0;
const DESCRIPTION_SIZE: f32 = 26.0;
const DESCRIPTION_LEADING: u32 = 38;
const POSTER_AVATAR: u32 = 96;
const PALE: [u8; 3] = [238, 239, 241];
const SECONDARY: [u8; 3] = [175, 178, 184];
const ICON_GAP: u32 = 12;

#[cfg(test)]
pub(super) fn render(card: &Card, assets: &HashMap<String, Vec<u8>>) -> Result<Vec<u8>> {
    render_with_output(card, assets, &nuono_plugin::ImageOutputSettings::default())
}

pub(super) fn render_with_output(
    card: &Card,
    assets: &HashMap<String, Vec<u8>>,
    output: &nuono_plugin::ImageOutputSettings,
) -> Result<Vec<u8>> {
    let metadata = card.metadata();
    let cover_url = card.poster_cover_url().context("poster cover is missing")?;
    let bytes = assets
        .get(cover_url)
        .context("poster cover asset is missing")?;
    let info = image_info(bytes)?;
    let comment_media = comments::Media::prepare(&metadata.comments, assets);
    let plan = layout_with_media(card, info, comment_media)?;
    let original = decode(bytes).context("cannot decode poster cover")?;
    let sharp = thumbnail_exact(&original, plan.cover_width, plan.cover_height)?;
    drop(original);

    // 先缩成小图再用 SIMD 高斯模糊并拉回画布尺寸，保持背景虚化耗时与原图尺寸无关。
    let tiny = sharp
        .resize_fit(
            80,
            plan.height.div_ceil(10).max(1),
            FitMode::Cover,
            ResizeFilter::Bilinear,
        )
        .context("poster background downsample failed")?;
    let blurred = tiny.blur(7).context("poster background blur failed")?;
    let background = blurred
        .resize_exact(WIDTH, plan.height, ResizeFilter::Bilinear)
        .context("poster background upsample failed")?;

    let mut canvas = Canvas::new(WIDTH, plan.height, Color::rgb(23, 25, 29))
        .context("cannot allocate poster canvas")?;
    canvas.paste(&background, 0, 0);

    let cover_x = (WIDTH - plan.cover_width) / 2;
    if plan.preview_y.is_none() {
        let faded = fade_bottom(&sharp, 0.60)?;
        canvas.paste(&faded, cover_x as i32, 0);
    }

    // 顶部保留封面清晰度，下半部分渐进暗化以保证浅色封面上的文字可读性。
    let dark = Color::rgb(12, 14, 18);
    let height_f = plan.height as f32;
    let gradient = if plan.preview_y.is_some() {
        LinearGradient::vertical(
            0.0,
            height_f,
            dark.with_opacity(0.73),
            dark.with_opacity(0.86),
        )
    } else {
        let split = (plan.title_y as f32 / height_f.max(1.0)).clamp(0.05, 0.95);
        LinearGradient::new(Point::new(0.0, 0.0), Point::new(0.0, height_f))
            .stop(0.0, dark.with_opacity(0.12))
            .stop(split * 0.5, dark.with_opacity(0.36))
            .stop(split, dark.with_opacity(0.60))
            .stop(1.0, dark.with_opacity(0.86))
    };
    canvas.fill_linear_gradient(
        Rect::new(0.0, 0.0, WIDTH as f32, height_f),
        Radius::ZERO,
        &gradient,
    );

    if let Some(preview_y) = plan.preview_y {
        let shorter_edge = sharp.width().min(sharp.height());
        let radius = 20.0_f32.min(shorter_edge as f32 / 2.0);
        canvas.paste_rounded(
            &sharp,
            cover_x as i32,
            preview_y as i32,
            Radius::uniform(radius),
        );
        draw_play_button(
            &mut canvas,
            (WIDTH / 2, preview_y + plan.cover_height / 2),
            shorter_edge,
        );
    }
    for (index, line) in plan.title.iter().enumerate() {
        draw_font(
            &mut canvas,
            &BOLD,
            line,
            MARGIN,
            plan.title_y + index as u32 * TITLE_LEADING,
            TITLE_SIZE,
            WHITE,
        );
    }
    for (index, line) in plan.details.iter().enumerate() {
        draw_text(
            &mut canvas,
            line,
            MARGIN,
            plan.details_y + index as u32 * 28,
            DETAIL_SIZE,
            SECONDARY,
        );
    }
    if let Some(id) = &plan.content_id {
        let (x, y) = if plan.content_id_inline {
            (
                WIDTH - MARGIN - text_width(id, DETAIL_SIZE).ceil() as u32,
                plan.details_y,
            )
        } else {
            (MARGIN, plan.details_y + plan.details.len() as u32 * 28)
        };
        draw_text(&mut canvas, id, x, y, DETAIL_SIZE, SECONDARY);
    }
    for (index, line) in plan.description.iter().enumerate() {
        draw_text(
            &mut canvas,
            line,
            MARGIN,
            plan.description_y + index as u32 * DESCRIPTION_LEADING,
            DESCRIPTION_SIZE,
            PALE,
        );
    }
    if !plan.stats.is_empty() {
        let cell_width = TEXT_WIDTH / plan.stats.len() as u32;
        for (index, (kind, number)) in plan.stats.iter().enumerate() {
            let number = ellipsize(number, 28.0, cell_width.saturating_sub(58));
            let number_width = text_width(&number, 28.0).ceil() as u32;
            let total_width = ICON_SIZE + ICON_GAP + number_width;
            let x = MARGIN + index as u32 * cell_width + cell_width.saturating_sub(total_width) / 2;
            draw_stat_icon(&mut canvas, *kind, x, plan.stats_y);
            draw_text(
                &mut canvas,
                &number,
                x + ICON_SIZE + ICON_GAP,
                plan.stats_y + 3,
                28.0,
                WHITE,
            );
            if plan.stat_labels {
                let label = kind.label();
                let label_x = MARGIN
                    + index as u32 * cell_width
                    + cell_width.saturating_sub(text_width(label, 17.0).ceil() as u32) / 2;
                draw_text(
                    &mut canvas,
                    label,
                    label_x,
                    plan.stats_y + ICON_SIZE + 7,
                    17.0,
                    SECONDARY,
                );
            }
        }
    }
    draw_author(&mut canvas, card, assets, &plan);
    if let Some(qr) = &plan.link_qr {
        let x = WIDTH - MARGIN - qr.size();
        qr.draw(&mut canvas, x, plan.author_y, Theme::Poster);
        let label = if plan.preview_y.is_some() {
            "扫码查看原帖"
        } else {
            LABEL
        };
        let label_width = text_width(label, 16.0).ceil() as u32;
        let label_x =
            (x + qr.size().saturating_sub(label_width) / 2).min(WIDTH - MARGIN - label_width);
        draw_text(
            &mut canvas,
            label,
            label_x,
            plan.author_y + qr.size() + 8,
            16.0,
            SECONDARY,
        );
    }
    for (index, line) in plan.author_details.iter().enumerate() {
        draw_text(
            &mut canvas,
            line,
            MARGIN,
            plan.author_details_y + index as u32 * 28,
            DETAIL_SIZE,
            SECONDARY,
        );
    }
    comments::draw(
        &mut canvas,
        assets,
        &plan.comments,
        &plan.comment_media,
        plan.comments_y,
        comments::Palette::POSTER,
    );
    draw_text(
        &mut canvas,
        "Nuono · URL 解析",
        MARGIN,
        plan.footer_y,
        17.0,
        SECONDARY,
    );
    if let Some(platform) = metadata.platform {
        let label = platform.display_name();
        let x = WIDTH - MARGIN - text_width(label, 17.0).ceil() as u32;
        draw_text(&mut canvas, label, x, plan.footer_y, 17.0, SECONDARY);
    }
    rounded_card(canvas, output)
}

/// 将封面底部的预乘透明度平滑过渡到 0，使其自然融入模糊背景。
fn fade_bottom(image: &Image, start_ratio: f32) -> Result<Image> {
    let width = image.width();
    let height = image.height();
    let fade_start = height as f32 * start_ratio;
    let mut data = image.as_premultiplied_rgba8().to_vec();
    let row_bytes = width as usize * 4;
    for y in (fade_start.floor() as u32)..height {
        let fade = smoothstep(fade_start, height as f32, y as f32);
        let keep = ((1.0 - fade) * 255.0).round() as u32;
        let row = &mut data[y as usize * row_bytes..(y as usize + 1) * row_bytes];
        for px in row.as_chunks_mut::<4>().0 {
            if keep == 0 {
                px.fill(0);
            } else if keep < 255 {
                let a = ((u32::from(px[3]) * keep + 127) / 255) as u8;
                px[0] = (((u32::from(px[0]) * keep + 127) / 255) as u8).min(a);
                px[1] = (((u32::from(px[1]) * keep + 127) / 255) as u8).min(a);
                px[2] = (((u32::from(px[2]) * keep + 127) / 255) as u8).min(a);
                px[3] = a;
            }
        }
    }
    Image::from_premultiplied_rgba8(width, height, data).context("poster cover fade failed")
}

fn smoothstep(start: f32, end: f32, position: f32) -> f32 {
    let t = ((position - start) / (end - start).max(1.0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn draw_author(
    canvas: &mut Canvas,
    card: &Card,
    assets: &HashMap<String, Vec<u8>>,
    plan: &PosterLayout,
) {
    let radius = POSTER_AVATAR as f32 / 2.0;
    circle(
        canvas,
        MARGIN + POSTER_AVATAR / 2,
        plan.author_y + POSTER_AVATAR / 2,
        radius,
        [65, 70, 80],
        1.0,
    );
    let avatar = card
        .metadata()
        .avatar_url
        .as_deref()
        .and_then(|url| assets.get(url))
        .and_then(|bytes| {
            let info = image_info(bytes).ok()?;
            if u64::from(info.width) * u64::from(info.height) > MAX_AVATAR_PIXELS {
                return None;
            }
            decode(bytes).ok()
        });
    if let Some(avatar) = avatar {
        let _ = canvas.paste_circle(&avatar, MARGIN as i32, plan.author_y as i32, POSTER_AVATAR);
    } else {
        let initial = avatar_initial(&plan.author, "分");
        let x = MARGIN + POSTER_AVATAR.saturating_sub(text_width(&initial, 38.0).ceil() as u32) / 2;
        draw_text(canvas, &initial, x, plan.author_y + 24, 38.0, PALE);
    }
    let text_x = MARGIN + POSTER_AVATAR + 32;
    draw_font(
        canvas,
        &BOLD,
        &plan.author,
        text_x,
        plan.author_y + if plan.author_id.is_some() { 1 } else { 24 },
        38.0,
        WHITE,
    );
    if let Some(author_id) = &plan.author_id {
        draw_text(canvas, author_id, text_x, plan.author_y + 61, 26.0, PALE);
    }
}
