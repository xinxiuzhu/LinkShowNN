//! 有界图片头解析、EXIF 自动扶正、SIMD 缩略图与统一卡片输出编码。

use anyhow::{Context, Result, anyhow, ensure};
#[cfg(test)]
use nuono_canvas::Color;
use nuono_canvas::{Canvas, CanvasError, DecodeLimits, Image, Radius, ResizeFilter};

use super::limits::{MAX_DIMENSION, MAX_IMAGE_BYTES, MAX_IMAGE_PIXELS, MAX_PNG_BYTES};

#[derive(Clone, Copy)]
pub(super) struct ImageInfo {
    pub(super) width: u32,
    pub(super) height: u32,
}

impl ImageInfo {
    pub(super) fn display_dimensions(self) -> (u32, u32) {
        (self.width, self.height)
    }
}

pub(super) fn fit(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    let scale =
        (f64::from(max_width) / f64::from(width)).min(f64::from(max_height) / f64::from(height));
    (
        (f64::from(width) * scale).floor().max(1.0) as u32,
        (f64::from(height) * scale).floor().max(1.0) as u32,
    )
}

fn card_decode_limits() -> DecodeLimits {
    DecodeLimits::new()
        .max_bytes(MAX_IMAGE_BYTES)
        .max_dimensions(MAX_DIMENSION, MAX_DIMENSION)
        .max_pixels(MAX_IMAGE_PIXELS)
        .max_alloc(128 * 1024 * 1024)
}

fn map_canvas_error(err: CanvasError, fallback: &'static str) -> anyhow::Error {
    match err {
        CanvasError::ImageTooLarge { .. } => anyhow!("card image exceeds byte limit"),
        CanvasError::PixelLimitExceeded { .. } => anyhow!("card image exceeds pixel limit"),
        CanvasError::UnsupportedFormat(_) => anyhow!("unsupported card image format"),
        other => anyhow!(other).context(fallback),
    }
}

#[cfg(test)]
pub(super) fn dimensions(bytes: &[u8]) -> Result<(u32, u32)> {
    Ok(image_info(bytes)?.display_dimensions())
}

pub(super) fn image_info(bytes: &[u8]) -> Result<ImageInfo> {
    let info = Image::inspect(bytes, card_decode_limits())
        .map_err(|err| map_canvas_error(err, "invalid card image header"))?;
    Ok(ImageInfo {
        width: info.width,
        height: info.height,
    })
}

/// 校验格式与像素上限并解码为已按 EXIF 方向扶正的 `nuono-canvas` 位图。
pub(super) fn decode(bytes: &[u8]) -> Result<Image> {
    Image::decode_with_limits(bytes, card_decode_limits())
        .map_err(|err| map_canvas_error(err, "invalid card image data"))
}

/// 将已按 EXIF 扶正的位图用 SIMD 缩放到目标尺寸。
pub(super) fn thumbnail_exact(image: &Image, width: u32, height: u32) -> Result<Image> {
    image
        .resize_exact(width, height, ResizeFilter::Bilinear)
        .context("card image resize failed")
}

#[cfg(test)]
pub(super) fn encode_png(image: &Image) -> Result<Vec<u8>> {
    encode_card(image, &nuono_plugin::ImageOutputSettings::default())
}

#[cfg(test)]
pub(super) fn solid_png(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
    Canvas::new(width, height, Color::from(rgb))
        .expect("solid test canvas dimensions must be valid")
        .encode_png()
        .expect("solid test png encoding must succeed")
}

pub(super) fn encode_card(
    image: &Image,
    settings: &nuono_plugin::ImageOutputSettings,
) -> Result<Vec<u8>> {
    let output = nuono_plugin::image_output::encode(image, settings)?;
    ensure!(
        output.len() <= MAX_PNG_BYTES,
        "rendered card exceeds output byte limit"
    );
    Ok(output)
}

pub(super) fn rounded_card(
    mut canvas: Canvas,
    settings: &nuono_plugin::ImageOutputSettings,
) -> Result<Vec<u8>> {
    canvas.round_corners(Radius::uniform(42.0));
    encode_card(&canvas.into_image(), settings)
}
