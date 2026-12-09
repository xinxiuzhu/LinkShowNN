//! Production scheduling checks: real limit decisions and HTTP errors, controlled
//! platform receipts. The proxy serves fixtures without forwarding to any site.

use super::*;
use crate::{
    config::ResolverConfig,
    download::DownloadManager,
    resolver::{Card, ResolvedContent, bilibili::content::VideoContent},
};

fn clip(duration: u64) -> Resolved {
    let mut content = VideoContent(Default::default());
    content.0.title = "scheduled video fixture".into();
    content.0.duration = duration;
    content.0.video_urls = vec!["http://8.8.8.8/fixture.mp4".into()];
    Resolved::new(content)
}

fn state(
    rig: &Rig,
    directory: &tempfile::TempDir,
    duration: u64,
    max_mb: i64,
    proxy: Option<&str>,
) -> Arc<Mutex<RuntimeState>> {
    let config = ResolverConfig {
        enable_media_download: true,
        video_duration_maximum: duration,
        video_max_mb: max_mb,
        download_queue_limit: 1,
        ..Default::default()
    };
    Arc::new(Mutex::new(RuntimeState {
        downloads: Some(
            DownloadManager::new(proxy, 1, 1, max_mb, directory.path().to_owned()).unwrap(),
        ),
        config,
        tasks: Some(rig.tasks.clone()),
        media_delivery_slots: Some(Arc::new(tokio::sync::Semaphore::new(1))),
        host_bot: Some(rig.bot.clone()),
        ..Default::default()
    }))
}

fn event(rig: &Rig) -> Value {
    json!({
        "route": rig.route,
        "post_type": "message",
        "message_type": "group",
        "group_id": "000-group-openid",
        "user_id": "000-user-openid",
        "message_id": "configured-limit-test",
    })
}

async fn confirm_card(rig: &mut Rig, first: CardFirst) {
    let send = tokio::spawn(first.send(poster()));
    let image = bounded(rig.calls.recv()).await.unwrap();
    assert_eq!(image.action["params"]["message"][0]["type"], "image");
    assert!(
        rig.calls.try_recv().is_err(),
        "reason must wait for the image receipt"
    );
    assert!(rig.notifications.try_recv().is_err());
    image.receipt.send(Ok(Value::Null)).unwrap();
    bounded(send).await.unwrap().unwrap();
}

async fn confirm_notice(rig: &mut Rig, expected: &[&str]) {
    let notice = bounded(rig.calls.recv()).await.unwrap();
    let segments = notice.action["params"]["message"].as_array().unwrap();
    assert_eq!(segments.len(), 1);
    assert_eq!(segments[0]["type"], "text");
    let text = segments[0]["data"]["text"].as_str().unwrap();
    for part in expected {
        assert!(text.contains(part), "{text} lacks {part}");
    }
    assert_eq!(
        notice.action["params"]["message_id"],
        "configured-limit-test"
    );
    assert!(
        rig.notifications.try_recv().is_err(),
        "reason must await a platform receipt"
    );
    notice.receipt.send(Ok(Value::Null)).unwrap();
    rig.tasks.shutdown().await;
    assert!(
        rig.calls.try_recv().is_err(),
        "no video may follow a skipped download"
    );
}

#[tokio::test]
async fn production_duration_skip_sends_an_explanation_after_the_card() {
    let mut rig = Rig::onebot();
    let directory = tempfile::tempdir().unwrap();
    let runtime = state(&rig, &directory, 60, 49, None);
    let incoming = event(&rig);
    let first = schedule(&runtime, &Event::new(&incoming), &clip(120), 60).unwrap();
    assert!(rig.calls.try_recv().is_err());
    confirm_card(&mut rig, first).await;
    confirm_notice(&mut rig, &["时长", "120", "60", "跳过下载"]).await;
    assert_eq!(runtime.lock().unwrap().metrics.skipped_duration, 1);
    assert!(
        std::fs::read_dir(directory.path())
            .unwrap()
            .next()
            .is_none()
    );
}

#[tokio::test]
async fn rejected_card_cancels_the_production_skip_notice() {
    let mut rig = Rig::onebot();
    let directory = tempfile::tempdir().unwrap();
    let runtime = state(&rig, &directory, 60, 49, None);
    let incoming = event(&rig);
    let first = schedule(&runtime, &Event::new(&incoming), &clip(120), 60).unwrap();
    let send = tokio::spawn(first.send(poster()));
    let image = bounded(rig.calls.recv()).await.unwrap();
    image
        .receipt
        .send(Err(NuonoError::MessageSend(
            "fixture image rejected".into(),
        )))
        .unwrap();
    assert!(bounded(send).await.unwrap().is_err());
    rig.tasks.shutdown().await;
    assert!(rig.calls.try_recv().is_err());
    assert!(rig.notifications.try_recv().is_err());
}

#[tokio::test]
async fn cache_miss_with_full_download_queue_preserves_card_then_reason_without_http() {
    let mut rig = Rig::onebot();
    let directory = tempfile::tempdir().unwrap();
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    proxy.set_nonblocking(true).unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    let runtime = state(&rig, &directory, 480, 49, Some(&proxy_url));
    let held = runtime
        .lock()
        .unwrap()
        .downloads
        .as_ref()
        .unwrap()
        .try_reserve()
        .unwrap();
    let incoming = event(&rig);
    let first = schedule(&runtime, &Event::new(&incoming), &clip(120), 480).unwrap();
    {
        let runtime = runtime.lock().unwrap();
        assert_eq!(runtime.metrics.queued, 1, "cache lookup is admitted first");
        assert_eq!(runtime.metrics.skipped, 0);
    }
    confirm_card(&mut rig, first).await;
    confirm_notice(&mut rig, &["队列已满", "跳过下载"]).await;
    {
        let runtime = runtime.lock().unwrap();
        assert_eq!(runtime.metrics.skipped, 1);
        assert_eq!(runtime.metrics.failed, 0);
        assert_eq!(runtime.metrics.completed, 0);
        assert!(runtime.metrics.last_error.is_none());
    }
    assert_eq!(
        proxy.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "a cache miss with no network queue capacity must never start HTTP"
    );
    assert!(
        std::fs::read_dir(directory.path())
            .unwrap()
            .next()
            .is_none()
    );
    drop(held);
}

#[tokio::test]
async fn pure_text_content_has_no_media_skip_notice() {
    #[derive(Debug)]
    struct Text;
    impl ResolvedContent for Text {
        fn card(&self) -> Card {
            Card::new().line("ordinary text")
        }
    }
    let rig = Rig::onebot();
    let directory = tempfile::tempdir().unwrap();
    let runtime = state(&rig, &directory, 480, 49, None);
    let incoming = event(&rig);
    assert!(schedule(&runtime, &Event::new(&incoming), &Resolved::new(Text), 480).is_none());
    rig.tasks.shutdown().await;
}

struct Proxy {
    url: String,
    served: oneshot::Receiver<()>,
    task: tokio::task::JoinHandle<()>,
}
impl Proxy {
    async fn new(response: impl Into<String>) -> Self {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let response = response.into();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (served, received) = oneshot::channel();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 1024];
            while !request.windows(4).any(|part| part == b"\r\n\r\n") {
                let size = socket.read(&mut buffer).await.unwrap();
                assert!(size > 0);
                request.extend_from_slice(&buffer[..size]);
                assert!(request.len() <= 16 * 1024);
            }
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with("GET http://8.8.8.8/fixture.mp4 "));
            assert!(!request.to_lowercase().contains("\r\ncookie:"));
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
            served.send(()).unwrap();
        });
        Self {
            url,
            served: received,
            task,
        }
    }
}
impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[test]
fn scheduled_base64_audio_fits_the_default_tokio_worker_stack() {
    // Exercise the same card -> background download -> record path as QQ Music,
    // including the SDK task scope and receipts, without contacting a platform.
    std::thread::Builder::new()
        .name("audio-delivery-regression".into())
        .stack_size(512 * 1024)
        .spawn(|| {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .thread_stack_size(2 * 1024 * 1024)
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                use base64::{Engine, engine::general_purpose::STANDARD};

                #[derive(Debug)]
                struct Audio;
                impl ResolvedContent for Audio {
                    fn card(&self) -> Card {
                        Card::new().line("audio fixture")
                    }

                    fn download_candidate(&self, _: u64) -> Option<DownloadCandidate> {
                        Some(DownloadCandidate::audio(
                            "http://8.8.8.8/fixture.mp4",
                            "history.mp3",
                            "https://y.qq.com/",
                        ))
                    }
                }

                let mut rig = Rig::onebot();
                let directory = tempfile::tempdir().unwrap();
                let audio = format!("ID3{}", "a".repeat(128 * 1024));
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{audio}",
                    audio.len()
                );
                let mut proxy = Proxy::new(response).await;
                let state = state(&rig, &directory, 480, 49, Some(&proxy.url));
                let incoming = event(&rig);
                let first = schedule(&state, &Event::new(&incoming), &Resolved::new(Audio), 480).unwrap();
                confirm_card(&mut rig, first).await;
                let media = bounded(rig.calls.recv()).await.unwrap();
                let segment = &media.action["params"]["message"][0];
                assert_eq!(segment["type"], "record");
                let file = segment["data"]["file"].as_str().unwrap();
                assert_eq!(STANDARD.decode(file.strip_prefix("base64://").unwrap()).unwrap(), audio.as_bytes());
                media.receipt.send(Ok(Value::Null)).unwrap();
                bounded(&mut proxy.served).await.unwrap();
                bounded(&mut proxy.task).await.unwrap();
                rig.tasks.shutdown().await;
                assert!(rig.calls.try_recv().is_err(), "audio must be sent once");
                assert!(rig.notifications.try_recv().is_err());
                assert_eq!(state.lock().unwrap().metrics.completed, 1);
            });
        })
        .unwrap()
        .join()
        .unwrap();
}

#[tokio::test]
async fn actual_declared_and_streamed_size_errors_produce_a_confirmed_followup_notice() {
    for (max_mb, response, limit) in [
        (
            1,
            "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: 1048577\r\nConnection: close\r\n\r\nunused",
            "1 MB",
        ),
        (
            0,
            "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n6\r\n123456\r\n0\r\n\r\n",
            "0 MB",
        ),
    ] {
        let mut rig = Rig::onebot();
        let directory = tempfile::tempdir().unwrap();
        let mut proxy = Proxy::new(response).await;
        let runtime = state(&rig, &directory, 480, max_mb, Some(&proxy.url));
        let incoming = event(&rig);
        let first = schedule(&runtime, &Event::new(&incoming), &clip(120), 480).unwrap();
        bounded(&mut proxy.served).await.unwrap();
        confirm_card(&mut rig, first).await;
        confirm_notice(
            &mut rig,
            &["视频文件大小", "超过配置上限", limit, "停止下载"],
        )
        .await;
        assert_eq!(runtime.lock().unwrap().metrics.failed, 1);
        assert!(
            std::fs::read_dir(directory.path())
                .unwrap()
                .next()
                .is_none()
        );
        bounded(&mut proxy.task).await.unwrap();
    }
}

#[tokio::test]
async fn production_capacity_trim_waits_for_media_receipt_and_then_removes_only_video() {
    let size = 1024 * 1024 + 1;
    for accepted in [true, false] {
        let mut rig = Rig::onebot();
        let directory = tempfile::tempdir().unwrap();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n{}",
            "v".repeat(size)
        );
        let mut proxy = Proxy::new(response).await;
        let runtime = state(&rig, &directory, 480, 49, Some(&proxy.url));
        let cleaner = {
            let mut runtime = runtime.lock().unwrap();
            runtime.config.media_transport = "local".into();
            runtime.cache_cleaner.clone()
        };
        cleaner
            .configure_with_capacity(
                &rig.tasks,
                directory.path().into(),
                Duration::ZERO,
                1024 * 1024,
            )
            .await
            .unwrap();
        let incoming = event(&rig);
        let first = schedule(&runtime, &Event::new(&incoming), &clip(120), 480).unwrap();
        confirm_card(&mut rig, first).await;
        let media = bounded(rig.calls.recv()).await.unwrap();
        let segment = &media.action["params"]["message"][0];
        assert_eq!(segment["type"], "video");
        let path = url::Url::parse(segment["data"]["file"].as_str().unwrap())
            .unwrap()
            .to_file_path()
            .unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), size as u64);
        let files: Vec<_> = std::fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(
            files.as_slice(),
            std::slice::from_ref(&path),
            "the cache must contain only the video"
        );

        let idle = directory
            .path()
            .join(format!("bilibili_idle.{}.mp4", uuid::Uuid::new_v4()));
        std::fs::write(&idle, b"idle").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&idle)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(std::time::SystemTime::UNIX_EPOCH))
            .unwrap();
        cleaner.request_capacity_check().await;
        bounded(async {
            while idle.exists() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        // Serialize behind that requested pass without reclaiming anything:
        // only the later receipt-triggered pass may remove the active video.
        crate::download::cache::trim_to_limit(directory.path(), 4 * 1024 * 1024)
            .await
            .unwrap();
        assert!(
            path.exists(),
            "media awaiting its receipt must remain leased"
        );
        assert!(rig.calls.try_recv().is_err());
        if accepted {
            media.receipt.send(Ok(Value::Null)).unwrap();
        } else {
            media
                .receipt
                .send(Err(NuonoError::MessageSend(
                    "fixture media rejected".into(),
                )))
                .unwrap();
        }
        bounded(async {
            while path.exists() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        assert!(
            std::fs::read_dir(directory.path())
                .unwrap()
                .next()
                .is_none()
        );
        assert_eq!(runtime.lock().unwrap().metrics.completed, 1);
        assert!(rig.calls.try_recv().is_err());
        assert!(rig.notifications.try_recv().is_err());
        bounded(&mut proxy.served).await.unwrap();
        bounded(&mut proxy.task).await.unwrap();
        cleaner.stop().await;
        rig.tasks.shutdown().await;
    }
}
