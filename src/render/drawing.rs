//! 卡片布局共用的几何图形绘制辅助，基于 `nuono-canvas` 矢量管线。

use nuono_canvas::{Canvas, Color, Point};

pub(super) const WHITE: [u8; 3] = [255, 255, 255];

pub(super) fn draw_play_button(
    canvas: &mut Canvas,
    (center_x, center_y): (u32, u32),
    smaller_side: u32,
) {
    if smaller_side < 32 {
        return;
    }
    let radius = (smaller_side as f32 / 6.0).clamp(12.0, 46.0);
    let cx = center_x as f32;
    let cy = center_y as f32;
    canvas.fill_circle(cx, cy, radius, Color::BLACK.with_opacity(0.20));
    let left = cx - radius * 0.25;
    let right = cx + radius * 0.48;
    let half_height = radius * 0.48;
    canvas.fill_polygon(
        &[
            Point::new(left, cy - half_height),
            Point::new(right, cy),
            Point::new(left, cy + half_height),
        ],
        Color::WHITE.with_opacity(0.90),
    );
}

pub(super) fn circle(
    canvas: &mut Canvas,
    center_x: u32,
    center_y: u32,
    radius: f32,
    color: [u8; 3],
    alpha: f32,
) {
    canvas.fill_circle(
        center_x as f32,
        center_y as f32,
        radius,
        Color::from(color).with_opacity(alpha),
    );
}
