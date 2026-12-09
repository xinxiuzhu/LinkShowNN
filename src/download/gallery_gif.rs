//! Convert a downloaded animation into a bounded looping GIF for gallery delivery.

use std::{path::Path, process::Stdio};

use anyhow::{Context, Result, ensure};
use tokio::{io::AsyncReadExt, process::Command};

/// Encodes every frame at its source dimensions. The caller owns the deadline.
pub(super) async fn from_mp4(bytes: &[u8], maximum: usize) -> Result<Vec<u8>> {
    let scratch = tempfile::tempdir()?;
    let input = scratch.path().join("animation.mp4");
    let palette = scratch.path().join("palette.png");
    tokio::fs::write(&input, bytes).await?;

    // Separate passes let FFmpeg compute one palette without buffering the clip.
    let status = ffmpeg(&input)
        .args([
            "-map",
            "0:v:0",
            "-vf",
            "palettegen=stats_mode=diff",
            "-frames:v",
            "1",
            "-update",
            "1",
        ])
        .arg(&palette)
        .status()
        .await
        .context("启动 FFmpeg 失败，请确认已安装 FFmpeg")?;
    ensure!(status.success(), "FFmpeg 生成 GIF 调色板失败");

    let mut child = ffmpeg(&input)
        .args(["-protocol_whitelist", "file", "-i"])
        .arg(&palette)
        .args([
            "-filter_complex_threads",
            "1",
            "-filter_complex",
            "[0:v:0][1:v:0]paletteuse=dither=bayer:bayer_scale=3:diff_mode=rectangle",
            "-an",
            "-sn",
            "-dn",
            "-loop",
            "0",
            "-f",
            "gif",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .context("启动 FFmpeg GIF 编码失败")?;
    let stdout = child.stdout.take().context("FFmpeg GIF 输出不可读")?;
    let mut gif = Vec::new();
    stdout
        .take(maximum as u64 + 1)
        .read_to_end(&mut gif)
        .await?;
    // Returning early kills the child and discards the partial animation.
    ensure!(gif.len() <= maximum, "转换后的 GIF 超过图片大小上限");
    ensure!(child.wait().await?.success(), "FFmpeg GIF 编码失败");
    ensure!(
        gif.starts_with(b"GIF89a") && gif.ends_with(&[0x3b]),
        "FFmpeg 未生成完整 GIF"
    );
    Ok(gif)
}

fn ffmpeg(input: &Path) -> Command {
    let binary = std::env::var_os("NUONO_FFMPEG_BIN").unwrap_or_else(|| "ffmpeg".into());
    let mut command = Command::new(binary);
    command
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-xerror",
            "-protocol_whitelist",
            "file",
            "-f",
            "mov",
            "-max_pixels",
            "16777216",
            "-threads",
            "2",
            "-i",
        ])
        .arg(input);
    command
}
