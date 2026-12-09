//! Pixel compositing and geometric primitives shared by card layouts.

use ::image::RgbImage;

pub(super) const WHITE: [u8; 3] = [255, 255, 255];

pub(super) fn rounded_coverage(
    (x, y): (u32, u32),
    (width, height): (u32, u32),
    radius: f32,
) -> f32 {
    let x = x as f32 + 0.5;
    let y = y as f32 + 0.5;
    let center_x = x.clamp(radius, width as f32 - radius);
    let center_y = y.clamp(radius, height as f32 - radius);
    let distance = ((x - center_x).powi(2) + (y - center_y).powi(2)).sqrt();
    (radius - distance).clamp(0.0, 1.0)
}

pub(super) fn draw_play_button(
    canvas: &mut RgbImage,
    (center_x, center_y): (u32, u32),
    smaller_side: u32,
) {
    if smaller_side < 32 {
        return;
    }
    let radius = (smaller_side as f32 / 6.0).clamp(12.0, 46.0);
    circle(canvas, center_x, center_y, radius, [0, 0, 0], 0.20);
    let left = center_x as f32 - radius * 0.25;
    let right = center_x as f32 + radius * 0.48;
    let half_height = radius * 0.48;
    for y in (center_y as f32 - half_height).floor() as u32
        ..=(center_y as f32 + half_height).ceil() as u32
    {
        for x in left.floor() as u32..=right.ceil() as u32 {
            let horizontal = (right - (x as f32 + 0.5)) / (right - left);
            let vertical = ((y as f32 + 0.5) - center_y as f32).abs();
            let coverage = (horizontal * half_height - vertical + 0.5).clamp(0.0, 1.0);
            if x as f32 + 0.5 >= left {
                blend(canvas, x, y, WHITE, coverage * 0.9);
            }
        }
    }
}

pub(super) fn circle(
    canvas: &mut RgbImage,
    center_x: u32,
    center_y: u32,
    radius: f32,
    color: [u8; 3],
    alpha: f32,
) {
    let extent = radius.ceil() as u32;
    for y in center_y.saturating_sub(extent)..=(center_y + extent).min(canvas.height() - 1) {
        for x in center_x.saturating_sub(extent)..=(center_x + extent).min(canvas.width() - 1) {
            let dx = x as f32 + 0.5 - center_x as f32;
            let dy = y as f32 + 0.5 - center_y as f32;
            let coverage = (radius - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
            blend(canvas, x, y, color, alpha * coverage);
        }
    }
}

pub(super) fn blend(canvas: &mut RgbImage, x: u32, y: u32, color: [u8; 3], alpha: f32) {
    if x >= canvas.width() || y >= canvas.height() || alpha <= 0.0 {
        return;
    }
    let pixel = canvas.get_pixel_mut(x, y);
    for channel in 0..3 {
        pixel[channel] = (f32::from(pixel[channel]) * (1.0 - alpha)
            + f32::from(color[channel]) * alpha)
            .round() as u8;
    }
}
