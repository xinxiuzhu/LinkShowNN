//! The proxy only serves canned responses. The media host is a public literal,
//! so guards are exercised without external DNS, forwarding or platform access.

use std::{collections::VecDeque, sync::Mutex};

use tokio::{io::AsyncReadExt, net::TcpListener, sync::oneshot, task::JoinHandle};

use super::*;

async fn read_request_headers(socket: &mut tokio::net::TcpStream) {
    let mut request = Vec::new();
    let mut buffer = [0; 1024];
    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
        let size = socket.read(&mut buffer).await.unwrap();
        assert!(size > 0, "fixture request ended before headers");
        request.extend_from_slice(&buffer[..size]);
        assert!(request.len() <= 16 * 1024);
    }
}

struct ProxyFixture {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl ProxyFixture {
    async fn new(responses: Vec<String>) -> Self {
        Self::binary(responses.into_iter().map(String::into_bytes).collect()).await
    }

    async fn binary(responses: Vec<Vec<u8>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let observations = requests.clone();
        let (stop, mut stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            let mut responses = VecDeque::from(responses);
            loop {
                let mut socket = tokio::select! {
                    _ = &mut stopped => return,
                    accepted = listener.accept() => accepted.unwrap().0,
                };
                let request = tokio::time::timeout(Duration::from_secs(5), async {
                    let mut request = Vec::new();
                    let mut buffer = [0; 1024];
                    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                        let size = socket.read(&mut buffer).await.unwrap();
                        assert!(size > 0, "fixture request ended before headers");
                        request.extend_from_slice(&buffer[..size]);
                        assert!(request.len() <= 16 * 1024);
                    }
                    String::from_utf8(request).unwrap()
                })
                .await
                .expect("fixture request headers timed out");
                let target = request
                    .lines()
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap();
                assert!(
                    target.starts_with("http://8.8.8.8/"),
                    "fixture never forwards another host"
                );
                observations.lock().unwrap().push(request);
                let response = responses
                    .pop_front()
                    .expect("unexpected extra media request");
                socket.write_all(&response).await.unwrap();
                socket.shutdown().await.unwrap();
            }
        });
        Self {
            url,
            requests,
            stop: Some(stop),
            task: Some(task),
        }
    }

    async fn finish(mut self) -> Vec<String> {
        let _ = self.stop.take().unwrap().send(());
        self.task.take().unwrap().await.unwrap();
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for ProxyFixture {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

fn response(status: &str, content_type: Option<&str>, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{}Connection: close\r\n\r\n{body}",
        body.len(),
        content_type
            .map(|mime| format!("Content-Type: {mime}\r\n"))
            .unwrap_or_default(),
    )
}

fn manager(fixture: &ProxyFixture, directory: &tempfile::TempDir) -> DownloadManager {
    DownloadManager::new(Some(&fixture.url), 1, 1, -1, directory.path().to_owned()).unwrap()
}

fn candidate() -> DownloadCandidate {
    DownloadCandidate::video(
        "http://8.8.8.8/primary.mp4",
        "v.mp4",
        "https://www.douyin.com/",
    )
    .with_fallback_urls(["http://8.8.8.8/backup.mp4".to_owned()])
}

async fn download(manager: &DownloadManager, candidate: &DownloadCandidate) -> Result<Downloaded> {
    tokio::time::timeout(
        Duration::from_secs(5),
        manager.try_reserve().unwrap().download(candidate),
    )
    .await
    .expect("download fixture stalled")
}

fn files(directory: &tempfile::TempDir) -> Vec<PathBuf> {
    std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

#[tokio::test]
async fn forbidden_primary_uses_backup_and_keeps_referer_without_cookie() {
    let fixture = ProxyFixture::new(vec![
        response("403 Forbidden", None, ""),
        response("200 OK", Some("video/mp4"), "complete-media"),
    ])
    .await;
    let directory = tempfile::tempdir().unwrap();
    let result = download(&manager(&fixture, &directory), &candidate())
        .await
        .unwrap();
    assert_eq!(std::fs::read(&result.path).unwrap(), b"complete-media");
    assert_eq!(files(&directory), [result.path]);
    let requests = fixture.finish().await;
    assert_eq!(requests.len(), 2);
    assert!(requests[0].starts_with("GET http://8.8.8.8/primary.mp4 "));
    assert!(requests[1].starts_with("GET http://8.8.8.8/backup.mp4 "));
    for request in requests {
        let request = request.to_ascii_lowercase();
        assert!(request.contains("\r\nreferer: https://www.douyin.com/\r\n"));
        assert!(!request.contains("\r\ncookie:"));
    }
}

#[tokio::test]
async fn truncated_primary_is_removed_before_backup_reuses_the_partial_path() {
    let fixture = ProxyFixture::new(vec![
        "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: 128\r\nConnection: close\r\n\r\npartial".into(),
        response("200 OK", None, "backup-only"),
    ]).await;
    let directory = tempfile::tempdir().unwrap();
    let result = download(&manager(&fixture, &directory), &candidate())
        .await
        .unwrap();
    assert_eq!(std::fs::read(&result.path).unwrap(), b"backup-only");
    assert_eq!(files(&directory), [result.path]);
    assert_eq!(fixture.finish().await.len(), 2);
}

#[tokio::test]
async fn html_and_json_are_not_published_and_manual_backups_still_stop_after_three_sources() {
    let fixture = ProxyFixture::new(vec![
        response(
            "200 OK",
            Some("Text/HTML; charset=utf-8"),
            "<html>verification</html>",
        ),
        response("200 OK", Some("application/json"), "{\"error\":1}"),
        response("404 Not Found", None, ""),
        response("200 OK", Some("video/mp4"), "must-not-request"),
    ])
    .await;
    let directory = tempfile::tempdir().unwrap();
    let mut sources = candidate();
    sources.fallback_urls = vec![
        "http://8.8.8.8/backup.mp4".into(),
        "http://8.8.8.8/third.mp4".into(),
        "http://8.8.8.8/fourth.mp4".into(),
    ];
    assert!(
        download(&manager(&fixture, &directory), &sources)
            .await
            .is_err()
    );
    assert!(files(&directory).is_empty());
    assert_eq!(fixture.finish().await.len(), 3);
}

#[tokio::test]
async fn declared_and_streamed_size_limits_do_not_request_smaller_backups() {
    for primary in [
        response("200 OK", Some("video/mp4"), "123456"),
        "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n6\r\n123456\r\n0\r\n\r\n".into(),
    ] {
        let fixture = ProxyFixture::new(vec![primary, response("200 OK", Some("video/mp4"), "tiny")]).await;
        let directory = tempfile::tempdir().unwrap();
        let mut downloader = manager(&fixture, &directory);
        downloader.max_bytes = Some(4);
        let error = download(&downloader, &candidate()).await.unwrap_err();
        assert!(error.downcast_ref::<MediaSizeLimit>().is_some());
        assert!(files(&directory).is_empty());
        assert_eq!(fixture.finish().await.len(), 1);
    }
}

#[tokio::test]
async fn private_fallback_and_redirect_are_rejected_before_requesting_the_private_target() {
    let fixture = ProxyFixture::new(vec![response("403 Forbidden", None, "")]).await;
    let directory = tempfile::tempdir().unwrap();
    let private = DownloadCandidate::video(
        "http://8.8.8.8/primary.mp4",
        "v.mp4",
        "https://www.douyin.com/",
    )
    .with_fallback_urls(["http://127.0.0.1/private.mp4".into()]);
    let error = download(&manager(&fixture, &directory), &private)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("private or non-global"));
    assert!(files(&directory).is_empty());
    assert_eq!(fixture.finish().await.len(), 1);

    let fixture = ProxyFixture::new(vec![
        "HTTP/1.1 302 Found\r\nLocation: http://192.168.1.2/private.mp4\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
        response("200 OK", Some("video/mp4"), "safe-backup"),
    ]).await;
    let result = download(&manager(&fixture, &directory), &candidate())
        .await
        .unwrap();
    assert_eq!(std::fs::read(&result.path).unwrap(), b"safe-backup");
    let requests = fixture.finish().await;
    assert_eq!(requests.len(), 2);
    assert!(
        requests
            .iter()
            .all(|request| request.starts_with("GET http://8.8.8.8/"))
    );
}

fn hls_candidate() -> DownloadCandidate {
    DownloadCandidate::hls(
        "http://8.8.8.8/index.m3u8",
        "acfun.mp4",
        "https://www.acfun.cn/",
    )
}

fn ts_packets() -> String {
    format!("G{}", "A".repeat(187)).repeat(3)
}

fn playlist() -> &'static str {
    "#EXTM3U\n#EXTINF:1,\nfirst.ts?token=one\n#EXTINF:1,\nsecond.ts?token=two\n#EXT-X-ENDLIST\n"
}

#[tokio::test]
async fn hls_size_budget_accumulates_across_segments_and_stops_backups() {
    for oversized in [
        response("200 OK", Some("video/mp2t"), "456"),
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n3\r\n456\r\n0\r\n\r\n".into(),
    ] {
        let fixture = ProxyFixture::new(vec![response("200 OK", None, playlist()), response("200 OK", None, &ts_packets()), oversized]).await;
        let directory = tempfile::tempdir().unwrap();
        let mut downloader = manager(&fixture, &directory);
        downloader.max_bytes = Some(ts_packets().len() as u64 + 2);
        let candidate = hls_candidate().with_fallback_urls(["http://8.8.8.8/backup.m3u8".into()]);
        let error = download(&downloader, &candidate).await.unwrap_err();
        assert!(error.is::<MediaSizeLimit>());
        assert!(files(&directory).is_empty());
        let requests = fixture.finish().await;
        assert_eq!(requests.len(), 3);
        assert!(requests[1].contains("first.ts?token=one"));
        assert!(requests[2].contains("second.ts?token=two"));
    }
}

#[tokio::test]
async fn hls_failed_source_does_not_reset_transfer_budget() {
    let fixture = ProxyFixture::new(vec![
        response("200 OK", None, playlist()),
        response("200 OK", None, &ts_packets()),
        response("403 Forbidden", None, ""),
        response("200 OK", None, playlist()),
        response("200 OK", None, &ts_packets()),
    ])
    .await;
    let directory = tempfile::tempdir().unwrap();
    let mut downloader = manager(&fixture, &directory);
    downloader.max_bytes = Some(ts_packets().len() as u64 + 2);
    let candidate = hls_candidate().with_fallback_urls(["http://8.8.8.8/backup.m3u8".into()]);
    let error = download(&downloader, &candidate).await.unwrap_err();
    assert!(error.is::<MediaSizeLimit>());
    assert!(files(&directory).is_empty());
    assert_eq!(fixture.finish().await.len(), 5);
}

#[tokio::test]
async fn hls_rejects_private_playlist_segments_and_redirects_without_leaving_files() {
    for responses in [
        vec![response("200 OK", None, "#EXTM3U\n#EXTINF:1,\nhttp://127.0.0.1/private.ts\n#EXT-X-ENDLIST")],
        vec![response("200 OK", None, playlist()), "HTTP/1.1 302 Found\r\nLocation: http://192.168.1.2/secret.ts\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()],
    ] {
        let count = responses.len();
        let fixture = ProxyFixture::new(responses).await;
        let directory = tempfile::tempdir().unwrap();
        let error = download(&manager(&fixture, &directory), &hls_candidate()).await.unwrap_err();
        assert!(error.to_string().contains("private or non-global"));
        assert!(files(&directory).is_empty());
        assert_eq!(fixture.finish().await.len(), count);
    }
}

#[tokio::test]
async fn hls_manifest_guard_rejects_live_encrypted_and_too_large_before_any_segment() {
    for text in [
        "#EXTM3U\n#EXTINF:1,\na.ts\n".to_owned(),
        "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"key\"\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST"
            .to_owned(),
        "x".repeat(hls::MAX_PLAYLIST_BYTES + 1),
    ] {
        let fixture = ProxyFixture::new(vec![response("200 OK", None, &text)]).await;
        let directory = tempfile::tempdir().unwrap();
        assert!(
            download(&manager(&fixture, &directory), &hls_candidate())
                .await
                .is_err()
        );
        assert!(files(&directory).is_empty());
        assert_eq!(fixture.finish().await.len(), 1);
    }
}

#[tokio::test]
async fn cancelling_hls_segment_transfer_cleans_scratch_and_releases_reservation() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    let (ready_tx, ready_rx) = oneshot::channel();
    let server = tokio::spawn(async move {
        let mut socket = listener.accept().await.unwrap().0;
        read_request_headers(&mut socket).await;
        socket
            .write_all(response("200 OK", None, playlist()).as_bytes())
            .await
            .unwrap();
        socket.shutdown().await.unwrap();
        let mut socket = listener.accept().await.unwrap().0;
        read_request_headers(&mut socket).await;
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 1000000\r\nConnection: close\r\n\r\npartial",
            )
            .await
            .unwrap();
        ready_tx.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    let directory = tempfile::tempdir().unwrap();
    let downloader =
        DownloadManager::new(Some(&proxy), 1, 1, -1, directory.path().to_owned()).unwrap();
    let reservation = downloader.try_reserve().unwrap();
    let task = tokio::spawn(async move { reservation.download(&hls_candidate()).await });
    tokio::time::timeout(Duration::from_secs(5), ready_rx)
        .await
        .unwrap()
        .unwrap();
    // Wait until creation has happened rather than relying on timing sleeps.
    for _ in 0..100 {
        if !files(&directory).is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(files(&directory).is_empty());
    assert!(downloader.try_reserve().is_some());
    server.abort();
}

#[tokio::test]
#[ignore = "requires local ffmpeg and ffprobe; synthetic media only"]
async fn hls_local_remux_copies_h264_aac_into_mp4_and_uses_final_manifest_url() {
    let inputs = tempfile::tempdir().unwrap();
    let playlist_path = inputs.path().join("index.m3u8");
    let generation = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=10",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100",
            "-t",
            "2",
            "-c:v",
            "libx264",
            "-g",
            "10",
            "-c:a",
            "aac",
            "-f",
            "hls",
            "-hls_time",
            "1",
            "-hls_list_size",
            "0",
            "-hls_segment_filename",
        ])
        .arg(inputs.path().join("segment%d.ts"))
        .arg(&playlist_path)
        .output()
        .await
        .unwrap();
    assert!(
        generation.status.success(),
        "{}",
        String::from_utf8_lossy(&generation.stderr)
    );
    let text = std::fs::read_to_string(&playlist_path).unwrap();
    let mut responses = vec![b"HTTP/1.1 302 Found\r\nLocation: /final/index.m3u8?token=manifest\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(), response("200 OK", None, &text).into_bytes()];
    let mut sizes = 0;
    for line in text
        .lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
    {
        let body = std::fs::read(inputs.path().join(line)).unwrap();
        sizes += body.len();
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend(body);
        responses.push(response);
    }
    let fixture = ProxyFixture::binary(responses).await;
    let directory = tempfile::tempdir().unwrap();
    let result = download(&manager(&fixture, &directory), &hls_candidate())
        .await
        .unwrap();
    let bytes = std::fs::read(&result.path).unwrap();
    assert_eq!(bytes.get(4..8), Some(b"ftyp".as_slice()));
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-show_streams", "-of", "json"])
        .arg(&result.path)
        .output()
        .await
        .unwrap();
    assert!(probe.status.success());
    let streams: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    assert_eq!(streams["streams"][0]["codec_name"], "h264");
    assert_eq!(streams["streams"][1]["codec_name"], "aac");
    assert_eq!(streams["streams"][0]["width"], 160);
    assert!(sizes > 0);
    assert_eq!(files(&directory), [result.path]);
    let requests = fixture.finish().await;
    assert!(requests[2].starts_with("GET http://8.8.8.8/final/segment0.ts "));
    assert!(
        requests
            .iter()
            .all(|request| !request.to_lowercase().contains("\r\ncookie:"))
    );
}

#[tokio::test]
async fn hls_missing_ffmpeg_is_terminal_and_does_not_redownload_backups() {
    let fixture = ProxyFixture::new(vec![
        response(
            "200 OK",
            None,
            "#EXTM3U\n#EXTINF:1,\none.ts\n#EXT-X-ENDLIST",
        ),
        response("200 OK", None, &ts_packets()),
    ])
    .await;
    let directory = tempfile::tempdir().unwrap();
    let mut downloader = manager(&fixture, &directory);
    downloader.ffmpeg_bin = directory.path().join("missing-ffmpeg").into_os_string();
    let candidate = hls_candidate().with_fallback_urls(["http://8.8.8.8/backup.m3u8".into()]);
    let error = download(&downloader, &candidate).await.unwrap_err();
    assert!(error.is::<FfmpegUnavailable>());
    assert!(files(&directory).is_empty());
    assert_eq!(fixture.finish().await.len(), 2);
}

#[tokio::test]
async fn hls_disguised_playlist_is_not_passed_to_local_ffmpeg() {
    let fixture = ProxyFixture::new(vec![
        response(
            "200 OK",
            None,
            "#EXTM3U\n#EXTINF:1,\none.ts\n#EXT-X-ENDLIST",
        ),
        response(
            "200 OK",
            Some("application/octet-stream"),
            &format!("#EXTM3U\n{}", "x".repeat(600)),
        ),
    ])
    .await;
    let directory = tempfile::tempdir().unwrap();
    let error = download(&manager(&fixture, &directory), &hls_candidate())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not MPEG-TS"));
    assert!(files(&directory).is_empty());
    assert_eq!(fixture.finish().await.len(), 2);
}

#[cfg(unix)]
#[tokio::test]
async fn mux_and_hls_ffmpeg_disable_stdin_and_close_terminal_input() {
    use std::os::unix::fs::PermissionsExt;

    let tools = tempfile::tempdir().unwrap();
    let fake_ffmpeg = tools.path().join("fake-ffmpeg");
    // 验证调用方同时传入了 -nostdin 且把标准输入重定向到了空设备（非终端且立即返回 EOF）。
    std::fs::write(
        &fake_ffmpeg,
        r#"#!/bin/sh
set -eu
has_nostdin=0
last=""
for arg in "$@"; do
    if [ "$arg" = "-nostdin" ]; then
        has_nostdin=1
    fi
    last="$arg"
done
if [ "$has_nostdin" -ne 1 ]; then
    echo "missing -nostdin" >&2
    exit 1
fi
if [ -t 0 ]; then
    echo "stdin must not be a tty" >&2
    exit 1
fi
if [ -n "$(cat)" ]; then
    echo "stdin must be empty null device" >&2
    exit 1
fi
printf 'muxed-output' > "$last"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fake_ffmpeg, std::fs::Permissions::from_mode(0o700)).unwrap();

    // 1. 验证音视频分离合流路径（mux_with_ffmpeg）。
    let fixture = ProxyFixture::new(vec![
        response("200 OK", Some("video/mp4"), "video-stream"),
        response("200 OK", Some("audio/mp4"), "audio-stream"),
    ])
    .await;
    let directory = tempfile::tempdir().unwrap();
    let mut downloader = manager(&fixture, &directory);
    downloader.ffmpeg_bin = fake_ffmpeg.as_os_str().to_os_string();
    let dash = DownloadCandidate::video(
        "http://8.8.8.8/video.m4s",
        "dash.mp4",
        "https://www.bilibili.com/",
    )
    .with_audio("http://8.8.8.8/audio.m4s");
    let muxed = download(&downloader, &dash).await.unwrap();
    assert_eq!(std::fs::read(&muxed.path).unwrap(), b"muxed-output");
    assert_eq!(fixture.finish().await.len(), 2);

    // 2. 验证 HLS 合流路径（download_hls）。
    let fixture = ProxyFixture::new(vec![
        response(
            "200 OK",
            None,
            "#EXTM3U\n#EXTINF:1,\none.ts\n#EXT-X-ENDLIST",
        ),
        response("200 OK", None, &ts_packets()),
    ])
    .await;
    let directory = tempfile::tempdir().unwrap();
    let mut downloader = manager(&fixture, &directory);
    downloader.ffmpeg_bin = fake_ffmpeg.into_os_string();
    let remuxed = download(&downloader, &hls_candidate()).await.unwrap();
    assert_eq!(std::fs::read(&remuxed.path).unwrap(), b"muxed-output");
    assert_eq!(fixture.finish().await.len(), 2);
}
