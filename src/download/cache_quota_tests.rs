use super::*;
use std::fs::{File, FileTimes};

const ID: &str = "d765d594-621b-4fa7-a7c9-b4e084d663aa";
const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn media(directory: &Path, name: &str, extension: &str, size: u64, age: u64) -> PathBuf {
    let path = directory.join(format!("bilibili_{name}.{ID}.{extension}"));
    let file = File::create(&path).unwrap();
    file.set_len(size).unwrap();
    file.set_times(
        FileTimes::new().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(age)),
    )
    .unwrap();
    path
}

fn index(directory: &Path, key: &str) -> PathBuf {
    directory.join(format!("linkshownn_cache_{key}.json"))
}

#[tokio::test]
async fn quota_removes_oldest_media_first_and_keeps_exact_boundary() {
    let directory = tempfile::tempdir().unwrap();
    let newest = media(directory.path(), "newest", "mp4", 10, 4);
    let old = media(directory.path(), "old", "mp4", 10, 2);
    let oldest = media(directory.path(), "oldest", "mp4", 10, 1);
    let recent = media(directory.path(), "recent", "mp4", 10, 3);
    assert_eq!(trim_to_limit(directory.path(), 40).await.unwrap(), 0);
    assert_eq!(trim_to_limit(directory.path(), 20).await.unwrap(), 2);
    assert!(!oldest.exists());
    assert!(!old.exists());
    assert!(recent.exists());
    assert!(newest.exists());
    assert_eq!(trim_to_limit(directory.path(), 20).await.unwrap(), 0);
}

#[tokio::test]
async fn zero_disables_quota_and_missing_directory_is_ignored() {
    let directory = tempfile::tempdir().unwrap();
    let file = media(directory.path(), "old", "mp4", 30, 1);
    assert_eq!(trim_to_limit(directory.path(), 0).await.unwrap(), 0);
    assert!(file.exists());
    assert_eq!(
        trim_to_limit(&directory.path().join("missing"), 1)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn active_media_counts_toward_quota_but_survives_until_lease_release() {
    let directory = tempfile::tempdir().unwrap();
    let protected = media(directory.path(), "active", "mp4", 30, 1);
    let idle = media(directory.path(), "idle", "wav", 10, 2);
    let active = lease(&protected);
    assert_eq!(trim_to_limit(directory.path(), 20).await.unwrap(), 1);
    assert!(protected.exists());
    assert!(!idle.exists());
    assert_eq!(trim_to_limit(directory.path(), 20).await.unwrap(), 0);
    drop(active);
    assert_eq!(trim_to_limit(directory.path(), 20).await.unwrap(), 1);
    assert!(!protected.exists());
}

#[tokio::test]
async fn quota_counts_only_media_and_preserves_unrelated_files_thumbnails_and_nested_media() {
    let directory = tempfile::tempdir().unwrap();
    let owned = media(directory.path(), "owned", "mp4", 20, 1);
    let thumbnail = media(directory.path(), "owned", "thumb.jpg", 500, 1);
    let unrelated = directory.path().join("personal.mp4");
    fs::write(&unrelated, [0_u8; 500]).unwrap();
    let invalid = index(directory.path(), KEY);
    fs::write(&invalid, [0_u8; 500]).unwrap();
    let nested = directory.path().join("nested");
    fs::create_dir(&nested).unwrap();
    let nested_media = media(&nested, "nested", "mp4", 500, 1);
    assert_eq!(trim_to_limit(directory.path(), 20).await.unwrap(), 0);
    assert_eq!(trim_to_limit(directory.path(), 19).await.unwrap(), 1);
    assert!(!owned.exists());
    assert!(thumbnail.exists());
    assert!(unrelated.exists());
    assert!(invalid.exists());
    assert!(nested_media.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn quota_never_follows_symlinks_and_honors_directory_alias_leases() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("media");
    fs::create_dir(&directory).unwrap();
    let alias = root.path().join("alias");
    symlink(&directory, &alias).unwrap();
    let outside = media(root.path(), "outside", "mp4", 100, 1);
    let linked = directory.join(format!("bilibili_linked.{ID}.mp4"));
    symlink(&outside, &linked).unwrap();
    let linked_index = index(&directory, KEY);
    symlink(&outside, &linked_index).unwrap();
    let owned = media(&directory, "owned", "mp4", 20, 1);
    let active = lease(&alias.join(owned.file_name().unwrap()));
    assert_eq!(trim_to_limit(&directory, 1).await.unwrap(), 0);
    drop(active);
    assert_eq!(trim_to_limit(&alias, 1).await.unwrap(), 1);
    assert!(!owned.exists());
    assert!(linked.exists());
    assert!(linked_index.exists());
    assert!(outside.exists());
}

#[tokio::test]
async fn concurrent_quota_passes_do_not_reclaim_the_same_excess_twice() {
    let directory = tempfile::tempdir().unwrap();
    let oldest = media(directory.path(), "oldest", "mp4", 10, 1);
    let recent = media(directory.path(), "recent", "mp4", 10, 2);
    let newest = media(directory.path(), "newest", "mp4", 10, 3);
    let (first, second, third) = tokio::join!(
        trim_to_limit(directory.path(), 20),
        trim_to_limit(directory.path(), 20),
        trim_to_limit(directory.path(), 20),
    );
    assert_eq!(first.unwrap() + second.unwrap() + third.unwrap(), 1);
    assert!(!oldest.exists());
    assert!(recent.exists());
    assert!(newest.exists());
}

#[tokio::test]
async fn quota_and_expiration_share_a_scan_lock() {
    let directory = tempfile::tempdir().unwrap();
    let old = media(directory.path(), "old", "mp4", 10, 1);
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let recent = media(directory.path(), "recent", "mp4", 10, now);
    let newest = media(directory.path(), "newest", "mp4", 10, now + 1);
    let (quota, expired) = tokio::join!(
        trim_to_limit(directory.path(), 20),
        cleanup_expired(directory.path(), Duration::from_secs(24 * 60 * 60)),
    );
    assert_eq!(quota.unwrap() + expired.unwrap(), 1);
    assert!(!old.exists());
    assert!(recent.exists());
    assert!(newest.exists());
}

#[test]
fn dropping_async_quota_cancels_a_queued_blocking_scan() {
    use std::{future::Future, task::Poll};

    let directory = tempfile::tempdir().unwrap();
    let path = media(directory.path(), "old", "mp4", 30, 1);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            ready_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        ready_rx.await.unwrap();
        let mut cleanup = Box::pin(trim_to_limit(directory.path(), 1));
        let state = std::future::poll_fn(|cx| Poll::Ready(cleanup.as_mut().poll(cx))).await;
        assert!(state.is_pending());
        drop(cleanup);
        release_tx.send(()).unwrap();
        blocker.await.unwrap();
    });
    drop(runtime);
    assert!(path.exists());
}
