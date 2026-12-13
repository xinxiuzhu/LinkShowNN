//! 已校验登录链接的轻量黑白二维码 PNG 渲染器，基于 `nuono-canvas`。

use anyhow::{Result, anyhow, ensure};
use nuono_canvas::{Canvas, Color as CanvasColor, Rect};
use qrcode::{Color, QrCode};

const MAX_URL_BYTES: usize = 2048;
const MAX_IMAGE_WIDTH: u32 = 1024;
const MAX_PNG_BYTES: usize = 256 * 1024;
const MODULE_PIXELS: u32 = 8;
const QUIET_ZONE_MODULES: u32 = 4;

/// 仅编码二维码矩阵，不在图像文本或错误信息中暴露登录链接。
pub(crate) fn render(url: &str) -> Result<Vec<u8>> {
    ensure!(
        !url.is_empty() && url.len() <= MAX_URL_BYTES,
        "login QR input exceeds limits"
    );
    let code = QrCode::new(url.as_bytes()).map_err(|_| anyhow!("cannot encode login QR"))?;
    let modules = u32::try_from(code.width()).map_err(|_| anyhow!("login QR exceeds limits"))?;
    let width = (modules + QUIET_ZONE_MODULES * 2) * MODULE_PIXELS;
    ensure!(width <= MAX_IMAGE_WIDTH, "login QR exceeds limits");

    let mut canvas = Canvas::new(width, width, CanvasColor::WHITE)
        .map_err(|_| anyhow!("cannot encode login QR image"))?;
    let margin = QUIET_ZONE_MODULES * MODULE_PIXELS;
    let module_size = MODULE_PIXELS as f32;
    for module_y in 0..modules {
        for module_x in 0..modules {
            if code[(module_x as usize, module_y as usize)] != Color::Dark {
                continue;
            }
            let left = (margin + module_x * MODULE_PIXELS) as f32;
            let top = (margin + module_y * MODULE_PIXELS) as f32;
            canvas.fill_rect(
                Rect::new(left, top, module_size, module_size),
                CanvasColor::BLACK,
            );
        }
    }

    let png = canvas
        .encode_png()
        .map_err(|_| anyhow!("cannot encode login QR image"))?;
    ensure!(png.len() <= MAX_PNG_BYTES, "login QR image exceeds limits");
    Ok(png)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nuono_canvas::Image;

    const FAKE_URL: &str = "https://example.invalid/login?fake_key=not-a-login-challenge";

    #[test]
    fn png_has_an_exact_white_quiet_zone_and_integer_sized_modules() {
        let png = render(FAKE_URL).unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(png.len() <= MAX_PNG_BYTES);
        let img = Image::decode(&png).unwrap();
        let code = QrCode::new(FAKE_URL.as_bytes()).unwrap();
        let margin = QUIET_ZONE_MODULES * MODULE_PIXELS;
        let expected_width = (code.width() as u32 + QUIET_ZONE_MODULES * 2) * MODULE_PIXELS;
        assert_eq!(
            (img.width(), img.height()),
            (expected_width, expected_width)
        );
        assert!(expected_width <= MAX_IMAGE_WIDTH);

        for y in 0..expected_width {
            for x in 0..expected_width {
                let in_matrix = x >= margin
                    && y >= margin
                    && x < expected_width - margin
                    && y < expected_width - margin;
                let expected = if in_matrix
                    && code[(
                        ((x - margin) / MODULE_PIXELS) as usize,
                        ((y - margin) / MODULE_PIXELS) as usize,
                    )] == Color::Dark
                {
                    CanvasColor::BLACK
                } else {
                    CanvasColor::WHITE
                };
                assert_eq!(
                    img.pixel(x, y),
                    Some(expected),
                    "unexpected QR pixel at ({x}, {y})"
                );
            }
        }
    }

    #[test]
    fn input_limit_is_in_bytes_and_errors_do_not_expose_input() {
        for input in [
            String::new(),
            format!("private-fake-key-{}", "x".repeat(MAX_URL_BYTES)),
            "中".repeat(MAX_URL_BYTES / 2),
        ] {
            let error = render(&input).unwrap_err();
            assert_eq!(error.to_string(), "login QR input exceeds limits");
            assert!(!format!("{error:?}").contains("private-fake-key"));
        }
    }

    #[test]
    fn dense_qr_is_rejected_instead_of_reducing_module_pixels() {
        let input = format!(
            "https://example.invalid/private-fake-key?{}",
            "x".repeat(1800)
        );
        assert!(input.len() <= MAX_URL_BYTES);
        let code = QrCode::new(input.as_bytes()).unwrap();
        assert!((code.width() as u32 + QUIET_ZONE_MODULES * 2) * MODULE_PIXELS > MAX_IMAGE_WIDTH);
        let error = render(&input).unwrap_err();
        assert_eq!(error.to_string(), "login QR exceeds limits");
        assert!(!format!("{error:?}").contains("private-fake-key"));
    }
}
