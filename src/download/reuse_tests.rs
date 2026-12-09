//! Cache/flight integration uses a local HTTP proxy; no platform or external DNS.

use std::{
    collections::VecDeque,
    fs::{self, FileTimes},
    sync::Mutex,
    time::SystemTime,
};

use tokio::{
    io::AsyncReadExt,
    net::{TcpListener, TcpStream},
    sync::{Notify, oneshot},
    task::{JoinHandle, JoinSet},
};

use super::*;
use crate::download::{DownloadQueueFull, model::Reuse};

const DEADLINE: Duration = Duration::from_secs(5);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

enum Step {
    Reply {
        status: &'static str,
        body: String,
    },
    Held {
        body: String,
        release: oneshot::Receiver<()>,
        disconnected: oneshot::Sender<()>,
    },
}

fn ok(body: &str) -> Step {
    Step::Reply {
        status: "200 OK",
        body: body.into(),
    }
}

fn forbidden() -> Step {
    Step::Reply {
        status: "403 Forbidden",
        body: String::new(),
    }
}

fn held(body: &str) -> (Step, oneshot::Sender<()>, oneshot::Receiver<()>) {
    let (release, wait) = oneshot::channel();
    let (closed, disconnected) = oneshot::channel();
    (
        Step::Held {
            body: body.into(),
            release: wait,
            disconnected: closed,
        },
        release,
        disconnected,
    )
}

fn headers(status: &str, size: usize) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: video/mp4\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n"
    )
}

async fn serve(mut socket: TcpStream, step: Step) {
    match step {
        Step::Reply { status, body } => {
            socket
                .write_all(headers(status, body.len()).as_bytes())
                .await
                .unwrap();
            socket.write_all(body.as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        }
        Step::Held {
            body,
            release,
            disconnected,
        } => {
            let prefix = format!("{}{}", headers("200 OK", body.len()), &body[..1]);
            if socket.write_all(prefix.as_bytes()).await.is_err() {
                let _ = disconnected.send(());
                return;
            }
            let mut byte = [0; 1];
            tokio::select! {
                signal = release => {
                    signal.expect("held response release was dropped unexpectedly");
                    socket.write_all(&body.as_bytes()[1..]).await.unwrap();
                    socket.shutdown().await.unwrap();
                }
                read = socket.read(&mut byte) => {
                    assert!(matches!(read, Ok(0) | Err(_)), "fixture received unexpected request body");
                    let _ = disconnected.send(());
                }
            }
        }
    }
}

struct Proxy {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
    changed: Arc<Notify>,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl Proxy {
    async fn new(steps: Vec<Step>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let changed = Arc::new(Notify::new());
        let signal = changed.clone();
        let (stop, mut stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            let mut steps = VecDeque::from(steps);
            let mut connections = JoinSet::new();
            loop {
                let mut socket = tokio::select! {
                    _ = &mut stopped => break,
                    Some(completed) = connections.join_next(), if !connections.is_empty() => {
                        completed.unwrap();
                        continue;
                    }
                    accepted = listener.accept() => accepted.unwrap().0,
                };
                let request = tokio::time::timeout(DEADLINE, async {
                    let mut bytes = Vec::new();
                    let mut buffer = [0; 1024];
                    while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
                        let read = socket.read(&mut buffer).await.unwrap();
                        assert!(read > 0, "request ended before headers");
                        bytes.extend_from_slice(&buffer[..read]);
                        assert!(bytes.len() <= 16 * 1024);
                    }
                    String::from_utf8(bytes).unwrap()
                })
                .await
                .expect("fixture request headers stalled");
                assert!(
                    request.starts_with("GET http://8.8.8.8/"),
                    "proxy never forwards a request"
                );
                seen.lock().unwrap().push(request);
                signal.notify_waiters();
                let step = steps
                    .pop_front()
                    .expect("unexpected extra HTTP media request");
                connections.spawn(serve(socket, step));
            }
            connections.abort_all();
            while let Some(result) = connections.join_next().await {
                if let Err(error) = result {
                    assert!(error.is_cancelled(), "fixture handler panicked: {error}");
                }
            }
        });
        Self {
            url,
            requests,
            changed,
            stop: Some(stop),
            task: Some(task),
        }
    }

    async fn wait_requests(&self, minimum: usize) {
        tokio::time::timeout(DEADLINE, async {
            loop {
                let changed = self.changed.notified();
                if self.requests.lock().unwrap().len() >= minimum {
                    return;
                }
                changed.await;
            }
        })
        .await
        .expect("expected HTTP media request did not arrive");
    }

    async fn finish(mut self) -> Vec<String> {
        let _ = self.stop.take().unwrap().send(());
        self.task.take().unwrap().await.unwrap();
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

fn manager(proxy: &Proxy, directory: &tempfile::TempDir) -> DownloadManager {
    DownloadManager::new(Some(&proxy.url), 1, 1, -1, directory.path().to_owned())
        .unwrap()
        .with_cache_cleanup_hours(24)
}

fn candidate() -> DownloadCandidate {
    DownloadCandidate::video(
        "http://8.8.8.8/video.mp4?sign=first",
        "bilibili_fixture.mp4",
        "https://www.bilibili.com/",
    )
    .with_cache_identity("bilibili", "42", "100", "progressive:64:h264:aac")
}

async fn download(manager: &DownloadManager, candidate: &DownloadCandidate) -> Result<Downloaded> {
    tokio::time::timeout(
        DEADLINE,
        manager
            .try_reserve_for(candidate)
            .expect("reservation unexpectedly refused")
            .download(candidate),
    )
    .await
    .expect("cache download stalled")
}

fn files(directory: &tempfile::TempDir) -> Vec<PathBuf> {
    fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

fn age(path: &Path) {
    std::fs::File::open(path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(SystemTime::now() - DAY - Duration::from_secs(60)))
        .unwrap();
}

#[tokio::test]
async fn repeated_requests_and_manager_restart_reuse_one_download_across_signed_urls() {
    let proxy = Proxy::new(vec![ok("complete-video")]).await;
    let directory = tempfile::tempdir().unwrap();
    let downloader = manager(&proxy, &directory);
    let first = download(&downloader, &candidate()).await.unwrap();
    assert_eq!(first.reuse, Reuse::Downloaded);
    let path = first.path.clone();
    drop(first);
    let second = download(&downloader, &candidate()).await.unwrap();
    assert_eq!(second.path, path);
    assert_eq!(second.reuse, Reuse::Cached);
    drop(second);
    drop(downloader);
    let mut refreshed = candidate();
    refreshed.url = "http://8.8.8.8/another-cdn.mp4?sign=refreshed".into();
    refreshed.filename = "bilibili_renamed.mp4".into();
    let third = download(&manager(&proxy, &directory), &refreshed)
        .await
        .unwrap();
    assert_eq!(third.reuse, Reuse::Cached);
    assert_eq!(third.path, path);
    assert_eq!(fs::read(path).unwrap(), b"complete-video");
    let cached_files = files(&directory);
    assert_eq!(
        cached_files.len(),
        1,
        "cache must contain only the downloaded video"
    );
    assert_eq!(cached_files[0].extension().unwrap(), "mp4");
    assert_eq!(proxy.finish().await.len(), 1);
}

#[tokio::test]
async fn queue_limit_one_accepts_same_flight_but_rejects_another_video_after_cache_miss() {
    let (step, release, _closed) = held("complete-shared-video");
    let proxy = Proxy::new(vec![step]).await;
    let directory = tempfile::tempdir().unwrap();
    let downloader = manager(&proxy, &directory);
    let first = downloader.try_reserve_for(&candidate()).unwrap();
    let first = tokio::spawn(async move { first.download(&candidate()).await });
    proxy.wait_requests(1).await;
    let mut refreshed = candidate();
    refreshed.url = "http://8.8.8.8/video.mp4?sign=another-request".into();
    let second = downloader
        .try_reserve_for(&refreshed)
        .expect("same-key join consumes no queue slot even when CDN signature changes");
    let mut another = candidate();
    another.cache_identity.as_mut().unwrap().media_id = "43".into();
    let error = download(&downloader, &another).await.unwrap_err();
    assert!(error.is::<DownloadQueueFull>(), "{error:#}");
    let second = tokio::spawn(async move { second.download(&refreshed).await });
    release.send(()).unwrap();
    let first = tokio::time::timeout(DEADLINE, first)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let second = tokio::time::timeout(DEADLINE, second)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first.path, second.path);
    assert_eq!(first.reuse, Reuse::Downloaded);
    assert_eq!(second.reuse, Reuse::Shared);
    assert_eq!(proxy.finish().await.len(), 1);
}

#[tokio::test]
async fn cached_video_bypasses_a_full_network_queue_without_another_http_request() {
    let proxy = Proxy::new(vec![ok("already-downloaded-video")]).await;
    let directory = tempfile::tempdir().unwrap();
    let downloader = manager(&proxy, &directory);
    let original = download(&downloader, &candidate()).await.unwrap();
    let path = original.path.clone();
    drop(original);
    let held = downloader.try_reserve().unwrap();
    assert!(downloader.try_reserve().is_none());

    let cached = download(&downloader, &candidate()).await.unwrap();
    assert_eq!(cached.reuse, Reuse::Cached);
    assert_eq!(cached.path, path);
    assert_eq!(fs::read(path).unwrap(), b"already-downloaded-video");
    assert!(downloader.try_reserve().is_none());

    let mut missing = candidate();
    missing.cache_identity.as_mut().unwrap().media_id = "never-downloaded".into();
    let error = download(&downloader, &missing).await.unwrap_err();
    assert!(error.is::<DownloadQueueFull>(), "{error:#}");
    drop(held);
    assert!(downloader.try_reserve().is_some());
    assert_eq!(proxy.finish().await.len(), 1);
}

#[tokio::test]
async fn cancelling_the_first_request_does_not_cancel_another_waiter() {
    let (step, release, _closed) = held("surviving-shared-video");
    let proxy = Proxy::new(vec![step]).await;
    let directory = tempfile::tempdir().unwrap();
    let downloader = manager(&proxy, &directory);
    let first = downloader.try_reserve_for(&candidate()).unwrap();
    let first = tokio::spawn(async move { first.download(&candidate()).await });
    proxy.wait_requests(1).await;
    let second = downloader.try_reserve_for(&candidate()).unwrap();
    let second = tokio::spawn(async move { second.download(&candidate()).await });
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    release.send(()).unwrap();
    let result = tokio::time::timeout(DEADLINE, second)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(result.reuse, Reuse::Shared);
    assert_eq!(fs::read(result.path).unwrap(), b"surviving-shared-video");
    assert_eq!(proxy.finish().await.len(), 1);
}

#[tokio::test]
async fn all_waiters_cancelling_stops_http_cleans_partial_and_allows_retry() {
    let (step, _release, closed) = held("unfinished-video");
    let proxy = Proxy::new(vec![step, ok("retry-complete")]).await;
    let directory = tempfile::tempdir().unwrap();
    let downloader = manager(&proxy, &directory);
    let first = downloader.try_reserve_for(&candidate()).unwrap();
    let first = tokio::spawn(async move { first.download(&candidate()).await });
    proxy.wait_requests(1).await;
    let second = downloader.try_reserve_for(&candidate()).unwrap();
    let second = tokio::spawn(async move { second.download(&candidate()).await });
    first.abort();
    second.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    assert!(second.await.unwrap_err().is_cancelled());
    tokio::time::timeout(DEADLINE, closed)
        .await
        .expect("orphan HTTP download was not cancelled")
        .unwrap();
    tokio::time::timeout(DEADLINE, async {
        loop {
            if let Some(slot) = downloader.try_reserve() {
                drop(slot);
                if files(&directory).is_empty() {
                    break;
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("cancelled flight retained files or queue capacity");
    let retry = download(&downloader, &candidate()).await.unwrap();
    assert_eq!(retry.reuse, Reuse::Downloaded);
    assert_eq!(fs::read(retry.path).unwrap(), b"retry-complete");
    assert_eq!(proxy.finish().await.len(), 2);
}

#[tokio::test]
async fn failed_download_is_not_persisted_and_retry_can_then_be_cached() {
    let proxy = Proxy::new(vec![forbidden(), ok("retry-after-failure")]).await;
    let directory = tempfile::tempdir().unwrap();
    let downloader = manager(&proxy, &directory);
    assert!(download(&downloader, &candidate()).await.is_err());
    assert!(files(&directory).is_empty());
    let success = download(&downloader, &candidate()).await.unwrap();
    assert_eq!(success.reuse, Reuse::Downloaded);
    let path = success.path.clone();
    drop(success);
    let cached = download(&downloader, &candidate()).await.unwrap();
    assert_eq!(cached.reuse, Reuse::Cached);
    assert_eq!(cached.path, path);
    assert_eq!(proxy.finish().await.len(), 2);
}

#[tokio::test]
async fn platform_part_and_actual_rendition_never_share_a_file() {
    let proxy = Proxy::new(vec![
        ok("bili-p1-720"),
        ok("acfun-p1-720"),
        ok("bili-p2-720"),
        ok("bili-p1-1080"),
    ])
    .await;
    let directory = tempfile::tempdir().unwrap();
    let downloader = manager(&proxy, &directory);
    let mut requests = Vec::new();
    let mut paths = Vec::new();
    for (platform, part, rendition) in [
        ("bilibili", "100", "720:h264"),
        ("acfun", "100", "720:h264"),
        ("bilibili", "101", "720:h264"),
        ("bilibili", "100", "1080:h265"),
    ] {
        let mut request = candidate().with_cache_identity(platform, "42", part, rendition);
        request.filename = if platform == "acfun" {
            "acfun_ac42.mp4".into()
        } else {
            "linkshownn_video.mp4".into()
        };
        let result = download(&downloader, &request).await.unwrap();
        assert_eq!(result.reuse, Reuse::Downloaded);
        assert!(!paths.contains(&result.path));
        paths.push(result.path);
        requests.push(request);
    }
    for (request, expected) in requests.iter().zip(paths) {
        let result = download(&downloader, request).await.unwrap();
        assert_eq!(result.path, expected);
        assert_eq!(result.reuse, Reuse::Cached);
    }
    assert_eq!(proxy.finish().await.len(), 4);
}

#[tokio::test]
async fn current_size_limit_is_checked_before_reusing_existing_video() {
    let proxy = Proxy::new(vec![ok("eightbyt")]).await;
    let directory = tempfile::tempdir().unwrap();
    let result = download(&manager(&proxy, &directory), &candidate())
        .await
        .unwrap();
    drop(result);
    let mut limited = manager(&proxy, &directory);
    limited.max_bytes = Some(4);
    let error = download(&limited, &candidate()).await.unwrap_err();
    assert!(error.is::<MediaSizeLimit>(), "{error:#}");
    assert_eq!(proxy.finish().await.len(), 1);
}

#[tokio::test]
async fn expired_video_is_refetched_while_cleanup_respects_the_active_sender_lease() {
    let proxy = Proxy::new(vec![ok("original-video"), ok("fresh-video")]).await;
    let directory = tempfile::tempdir().unwrap();
    let downloader = manager(&proxy, &directory);
    let old = download(&downloader, &candidate()).await.unwrap();
    age(&old.path);
    assert_eq!(
        cache::cleanup_expired(directory.path(), DAY).await.unwrap(),
        0
    );
    let fresh = download(&downloader, &candidate()).await.unwrap();
    assert_eq!(fresh.reuse, Reuse::Downloaded);
    assert_ne!(fresh.path, old.path);
    assert_eq!(fs::read(&old.path).unwrap(), b"original-video");
    let old_path = old.path.clone();
    drop(old);
    assert_eq!(
        cache::cleanup_expired(directory.path(), DAY).await.unwrap(),
        1
    );
    assert!(!old_path.exists());
    assert!(fresh.path.exists());
    let path = fresh.path.clone();
    drop(fresh);
    assert_eq!(
        download(&downloader, &candidate()).await.unwrap().path,
        path
    );
    assert_eq!(proxy.finish().await.len(), 2);
}

#[tokio::test]
async fn disabling_cleanup_also_allows_reusing_old_complete_video() {
    let proxy = Proxy::new(vec![ok("retained-video")]).await;
    let directory = tempfile::tempdir().unwrap();
    let result = download(&manager(&proxy, &directory), &candidate())
        .await
        .unwrap();
    let path = result.path.clone();
    age(&path);
    drop(result);
    let no_expiry = manager(&proxy, &directory).with_cache_cleanup_hours(0);
    let cached = download(&no_expiry, &candidate()).await.unwrap();
    assert_eq!(cached.reuse, Reuse::Cached);
    assert_eq!(cached.path, path);
    assert_eq!(
        cache::cleanup_expired(directory.path(), Duration::ZERO)
            .await
            .unwrap(),
        0
    );
    assert_eq!(proxy.finish().await.len(), 1);
}

#[tokio::test]
async fn fallback_success_never_poison_primary_rendition_cache() {
    let proxy = Proxy::new(vec![
        forbidden(),
        ok("fallback-stream"),
        ok("primary-stream"),
    ])
    .await;
    let directory = tempfile::tempdir().unwrap();
    let downloader = manager(&proxy, &directory);
    let request = candidate().with_fallback_urls(["http://8.8.8.8/backup.mp4".into()]);
    let fallback = download(&downloader, &request).await.unwrap();
    assert!(!fallback.primary_source);
    assert_eq!(fs::read(&fallback.path).unwrap(), b"fallback-stream");
    assert!(
        files(&directory)
            .iter()
            .all(|file| file.extension().is_none_or(|extension| extension != "json"))
    );
    drop(fallback);
    let primary = download(&downloader, &request).await.unwrap();
    assert!(primary.primary_source);
    assert_eq!(primary.reuse, Reuse::Downloaded);
    assert_eq!(fs::read(&primary.path).unwrap(), b"primary-stream");
    let path = primary.path.clone();
    drop(primary);
    let cached = download(&downloader, &request).await.unwrap();
    assert_eq!(cached.reuse, Reuse::Cached);
    assert_eq!(cached.path, path);
    let requests = proxy.finish().await;
    assert_eq!(requests.len(), 3);
    assert!(requests[1].starts_with("GET http://8.8.8.8/backup.mp4 "));
}

#[tokio::test]
async fn dropping_unstarted_shared_reservations_releases_cache_capacity_without_occupying_queue() {
    let proxy = Proxy::new(Vec::new()).await;
    let directory = tempfile::tempdir().unwrap();
    let downloader = manager(&proxy, &directory);
    let first = downloader.try_reserve_for(&candidate()).unwrap();
    let second = downloader.try_reserve_for(&candidate()).unwrap();
    let queue = downloader
        .try_reserve()
        .expect("unstarted cache checks must not reserve the network queue");
    let mut checks = Vec::new();
    for index in 0..7 {
        let mut other = candidate();
        other.cache_identity.as_mut().unwrap().media_id = format!("cache-check-{index}");
        checks.push(
            downloader
                .try_reserve_for(&other)
                .expect("distinct cache checks use their own bounded capacity"),
        );
    }
    let mut other = candidate();
    other.cache_identity.as_mut().unwrap().media_id = "next".into();
    assert!(downloader.try_reserve_for(&other).is_none());
    drop(first);
    assert!(downloader.try_reserve_for(&other).is_none());
    drop(second);
    assert!(downloader.try_reserve_for(&other).is_some());
    assert!(downloader.try_reserve().is_none());
    drop(queue);
    assert!(downloader.try_reserve().is_some());
    drop(checks);
    assert!(proxy.finish().await.is_empty());
}

#[tokio::test]
async fn equivalent_cdn_backups_merge_across_signatures_and_success_is_reusable() {
    let (step, release, _closed) = held("equivalent-mirror-video");
    let proxy = Proxy::new(vec![forbidden(), step]).await;
    let directory = tempfile::tempdir().unwrap();
    let downloader = manager(&proxy, &directory);
    let request = candidate()
        .with_fallback_urls([
            "http://8.8.8.8/backup-one.mp4?sign=old".into(),
            "http://8.8.8.8/backup-two.mp4?sign=old".into(),
        ])
        .with_equivalent_fallbacks();
    let mut refreshed = request.clone();
    refreshed.url = "http://8.8.8.8/video.mp4?sign=new".into();
    refreshed.fallback_urls = vec![
        "http://8.8.8.8/backup-two.mp4?sign=new".into(),
        "http://8.8.8.8/backup-one.mp4?sign=new".into(),
    ];
    let first = downloader.try_reserve_for(&request).unwrap();
    let first = tokio::spawn(async move { first.download(&request).await });
    proxy.wait_requests(2).await;
    let second = downloader
        .try_reserve_for(&refreshed)
        .expect("verified same-rendition mirrors should merge despite new signatures and order");
    let second_request = refreshed.clone();
    let second = tokio::spawn(async move { second.download(&second_request).await });
    release.send(()).unwrap();
    let first = tokio::time::timeout(DEADLINE, first)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let second = tokio::time::timeout(DEADLINE, second)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!first.primary_source);
    assert_eq!(first.path, second.path);
    assert_eq!(second.reuse, Reuse::Shared);
    let path = first.path.clone();
    drop(first);
    drop(second);
    drop(downloader);
    let cached = download(&manager(&proxy, &directory), &refreshed)
        .await
        .unwrap();
    assert_eq!(cached.reuse, Reuse::Cached);
    assert_eq!(cached.path, path);
    assert_eq!(fs::read(path).unwrap(), b"equivalent-mirror-video");
    assert_eq!(proxy.finish().await.len(), 2);
}

#[tokio::test]
async fn truncated_cache_is_refetched_and_still_creates_only_mp4_files() {
    let proxy = Proxy::new(vec![ok("original-video"), ok("replacement-video")]).await;
    let directory = tempfile::tempdir().unwrap();
    let downloader = manager(&proxy, &directory);
    let first = download(&downloader, &candidate()).await.unwrap();
    let original_path = first.path.clone();
    drop(first);
    fs::write(&original_path, b"truncated").unwrap();
    let second = download(&downloader, &candidate()).await.unwrap();
    assert_eq!(second.reuse, Reuse::Downloaded);
    assert_ne!(second.path, original_path);
    let path = second.path.clone();
    assert_eq!(fs::read(&path).unwrap(), b"replacement-video");
    drop(second);
    let cached = download(&manager(&proxy, &directory), &candidate())
        .await
        .unwrap();
    assert_eq!(cached.reuse, Reuse::Cached);
    assert_eq!(cached.path, path);
    assert!(
        files(&directory)
            .iter()
            .all(|path| path.extension().unwrap() == "mp4")
    );
    assert_eq!(proxy.finish().await.len(), 2);
}
