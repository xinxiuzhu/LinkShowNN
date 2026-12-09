//! 音视频传输：内容内嵌（base64）、共享路径（local）或宿主短时效 URL。

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use nuono_plugin::{MessageSegment, SendableMessage};
use tokio::io::AsyncReadExt;

use crate::download::{DownloadCandidate, MediaKind};

/// 原始媒体预算；Base64 在线上约增大三分之一。
/// 下载允许 -1，但通过消息内嵌传输仍必须有内存上限。
pub(crate) const MAX_INLINE_MEDIA_BYTES: u64 = 64 * 1024 * 1024;

pub(crate) async fn media_message(
    candidate: &DownloadCandidate,
    path: &Path,
    transport: &str,
) -> Result<SendableMessage> {
    media_message_with_budget(candidate, path, transport, MAX_INLINE_MEDIA_BYTES).await
}

async fn media_message_with_budget(
    candidate: &DownloadCandidate,
    path: &Path,
    transport: &str,
    max_bytes: u64,
) -> Result<SendableMessage> {
    let file = match transport {
        "base64" => inline_file(path, max_bytes).await?.0,
        "local" => file_uri(path)?,
        _ => bail!("unsupported media transport"),
    };
    Ok(SendableMessage::Segment(media_segment(
        candidate.kind,
        file,
    )))
}

fn media_segment(kind: MediaKind, file: String) -> MessageSegment {
    match kind {
        MediaKind::Video => MessageSegment::video(file),
        MediaKind::Audio => MessageSegment::record(file),
    }
}

pub(crate) async fn url_media_message(
    candidate: &DownloadCandidate,
    url: &str,
) -> Result<SendableMessage> {
    ensure!(
        url.starts_with("https://") || url.starts_with("http://"),
        "media URL must be absolute http(s)"
    );
    Ok(SendableMessage::Segment(media_segment(
        candidate.kind,
        url.to_owned(),
    )))
}

fn file_uri(path: &Path) -> Result<String> {
    url::Url::from_file_path(path)
        .map(String::from)
        .map_err(|_| anyhow::anyhow!("local media path must be absolute"))
}

/// Encode incrementally with a small read buffer; do not also keep an entire
/// raw video allocation. Check both metadata and bytes actually read, including
/// files changed between metadata and reading.
async fn inline_file(path: &Path, max_bytes: u64) -> Result<(String, u64)> {
    let file = tokio::fs::File::open(path)
        .await
        .context("failed to open media for delivery")?;
    let metadata = file.metadata().await?;
    ensure!(
        metadata.is_file(),
        "media delivery source is not a regular file"
    );
    ensure!(metadata.len() > 0, "media delivery source is empty");
    ensure!(
        metadata.len() <= max_bytes,
        "inline media exceeds 64 MiB delivery budget; use a shared directory with local transport for larger files"
    );
    let capacity = usize::try_from(metadata.len().div_ceil(3) * 4 + 9)?;
    let mut encoded = String::with_capacity(capacity);
    encoded.push_str("base64://");
    let mut file = file.take(max_bytes + 1);
    // An inline array is embedded in every enclosing async state machine; in
    // debug builds their poll frames can exhaust a Tokio worker's stack.
    let mut buffer = vec![0u8; 48 * 1024 + 2];
    let mut carry = 0;
    let mut total = 0;
    loop {
        let read = file.read(&mut buffer[carry..]).await?;
        if read == 0 {
            STANDARD.encode_string(&buffer[..carry], &mut encoded);
            break;
        }
        total += read as u64;
        ensure!(
            total <= max_bytes,
            "inline media exceeds 64 MiB delivery budget; use a shared directory with local transport for larger files"
        );
        let available = carry + read;
        let complete = available / 3 * 3;
        STANDARD.encode_string(&buffer[..complete], &mut encoded);
        carry = available - complete;
        buffer.copy_within(complete..available, 0);
    }
    ensure!(total > 0, "media delivery source is empty");
    Ok((encoded, total))
}

#[cfg(test)]
mod tests;
