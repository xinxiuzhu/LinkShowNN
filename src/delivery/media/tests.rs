//! Content-transfer tests use local fixtures; the simulated peer never reads host paths.

use super::*;
use serde_json::Value;
use std::mem::size_of_val;

fn video() -> DownloadCandidate {
    DownloadCandidate::video(
        "https://cdn.example/video.mp4",
        "video.mp4",
        "https://example/",
    )
}

fn bytes(source: &Value) -> Vec<u8> {
    STANDARD
        .decode(source.as_str().unwrap().strip_prefix("base64://").unwrap())
        .unwrap()
}

#[test]
fn media_encoding_futures_keep_read_buffers_off_the_stack() {
    let candidate = video();
    let path = Path::new("unused.mp3");
    for (name, size) in [
        (
            "inline_file",
            size_of_val(&inline_file(path, MAX_INLINE_MEDIA_BYTES)),
        ),
        (
            "media_message",
            size_of_val(&media_message(&candidate, path, "base64")),
        ),
    ] {
        assert!(size < 8 * 1024, "{name} embeds {size} bytes in its future");
    }
}

#[test]
fn base64_audio_encoding_fits_a_small_stack() {
    std::thread::Builder::new()
        .name("audio-encoding-regression".into())
        .stack_size(256 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let directory = tempfile::tempdir().unwrap();
                    let path = directory.path().join("song.mp3");
                    let audio = b"ID3".repeat(48 * 1024);
                    tokio::fs::write(&path, &audio).await.unwrap();
                    let candidate = DownloadCandidate::audio(
                        "https://cdn.example/song.mp3",
                        "song.mp3",
                        "https://example/",
                    );
                    let message = media_message(&candidate, &path, "base64").await.unwrap();
                    let received = message.to_json();
                    assert_eq!(received[0]["type"], "record");
                    assert_eq!(bytes(&received[0]["data"]["file"]), audio);
                });
        })
        .unwrap()
        .join()
        .unwrap();
}

#[tokio::test]
async fn remote_video_contains_bytes_without_thumbnail_after_host_file_is_removed() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("video.mp4");
    let media_bytes = b"\x00\x00\x00\x18ftypmp42video-fixture";
    tokio::fs::write(&path, media_bytes).await.unwrap();
    let message = media_message(&video(), &path, "base64").await.unwrap();
    tokio::fs::remove_file(path).await.unwrap();

    let received = message.to_json();
    assert_eq!(received[0]["type"], "video");
    assert_eq!(bytes(&received[0]["data"]["file"]), media_bytes);
    assert!(received[0]["data"].get("thumb").is_none());
    assert!(received[0]["data"].get("cover").is_none());
}

#[tokio::test]
async fn mp3_uses_record_with_content() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("song.mp3");
    tokio::fs::write(&path, b"ID3audio-fixture").await.unwrap();
    let candidate = DownloadCandidate::audio(
        "https://cdn.example/song.mp3",
        "song.mp3",
        "https://example/",
    );
    let received = media_message(&candidate, &path, "base64")
        .await
        .unwrap()
        .to_json();
    assert_eq!(received[0]["type"], "record");
    assert_eq!(bytes(&received[0]["data"]["file"]), b"ID3audio-fixture");
    assert!(received[0]["data"].get("thumb").is_none());
}

#[tokio::test]
async fn incremental_base64_preserves_chunk_boundaries_and_padding() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source");
    for length in [1, 2, 3, 48 * 1024 + 1, 48 * 1024 + 2, 96 * 1024 + 3] {
        let original = (0..length)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        tokio::fs::write(&path, &original).await.unwrap();
        let (encoded, total) = inline_file(&path, length as u64).await.unwrap();
        assert_eq!(total, length as u64);
        assert_eq!(encoded, format!("base64://{}", STANDARD.encode(original)));
    }
}

#[tokio::test]
async fn inline_transport_enforces_media_budget_and_rejects_empty_or_missing_files() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("video");
    tokio::fs::write(&path, b"12345").await.unwrap();
    assert!(
        media_message_with_budget(&video(), &path, "base64", 4)
            .await
            .is_err()
    );
    assert!(
        media_message_with_budget(&video(), &path, "base64", 5)
            .await
            .is_ok()
    );
    tokio::fs::write(&path, []).await.unwrap();
    assert!(media_message(&video(), &path, "base64").await.is_err());
    assert!(
        media_message(&video(), directory.path(), "base64")
            .await
            .is_err()
    );
    tokio::fs::remove_file(path.clone()).await.unwrap();
    assert!(media_message(&video(), &path, "base64").await.is_err());
    assert!(media_message(&video(), &path, "invalid").await.is_err());
}

#[tokio::test]
async fn shared_directory_transport_uses_valid_file_uri_without_thumbnail() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("视频 #1.mp4");
    let encoded = media_message(&video(), &path, "local")
        .await
        .unwrap()
        .to_json();
    let source = encoded[0]["data"]["file"].as_str().unwrap();
    assert_eq!(
        url::Url::parse(source).unwrap().to_file_path().unwrap(),
        path
    );
    assert!(!source.contains('#'));
    assert!(encoded[0]["data"].get("thumb").is_none());
    assert!(
        media_message(&video(), Path::new("relative.mp4"), "local")
            .await
            .is_err()
    );
}

#[tokio::test]
#[ignore = "manual local media preparation; no platform sends"]
async fn downloaded_media_round_trip() {
    let path = std::path::PathBuf::from(
        std::env::var("LINKSHOWNN_MEDIA_TEST_PATH").expect("set a local downloaded video path"),
    );
    let prepared = media_message(&video(), &path, "base64")
        .await
        .unwrap()
        .to_json();
    let decoded = bytes(&prepared[0]["data"]["file"]);
    assert_eq!(decoded, tokio::fs::read(&path).await.unwrap());
    assert!(prepared[0]["data"].get("thumb").is_none());
    println!(
        "local media prepared without platform sends: video_bytes={}, transport=base64",
        decoded.len()
    );
}

#[tokio::test]
async fn url_transport_sends_a_link_instead_of_file_bytes() {
    let message = url_media_message(&video(), "https://bot.example.com/media/123.abc")
        .await
        .unwrap()
        .to_json();
    assert_eq!(message[0]["type"], "video");
    assert_eq!(
        message[0]["data"]["file"],
        "https://bot.example.com/media/123.abc"
    );
    assert!(!message.to_string().contains("base64://"));
}

#[tokio::test]
async fn url_transport_rejects_non_http_sources() {
    for source in ["file:///tmp/a.mp4", "ftp://example.com/a.mp4", "/tmp/a.mp4"] {
        assert!(
            url_media_message(&video(), source).await.is_err(),
            "{source}"
        );
    }
}

#[tokio::test]
async fn url_transport_reports_missing_host_capability_instead_of_falling_back() {
    let links = nuono_plugin::media_link::PluginMediaLinks::default();
    assert!(!links.is_supported());
    let error = links
        .link(std::path::Path::new("/tmp/anything.mp4"))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("不支持"));
}
