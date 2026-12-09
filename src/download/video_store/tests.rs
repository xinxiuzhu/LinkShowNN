use super::*;
use std::fs::FileTimes;

const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OTHER_KEY: &str = "1123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const ID: &str = "d765d594-621b-4fa7-a7c9-b4e084d663aa";

fn make_media(directory: &Path, bytes: &[u8]) -> Downloaded {
    let path = directory.join(format!("linkshownn_video.{}.mp4", uuid::Uuid::new_v4()));
    fs::write(&path, bytes).unwrap();
    Downloaded::new(path)
}

#[tokio::test]
async fn fresh_lookup_reuses_only_video_file_without_in_memory_state_or_sidecars() {
    let directory = tempfile::tempdir().unwrap();
    let original = make_media(directory.path(), b"complete video");
    let modified = fs::metadata(&original.path).unwrap().modified().unwrap();
    let media = publish(directory.path(), KEY, &original).await.unwrap();
    assert!(!original.path.exists());
    let path = media.path.clone();
    drop(media);
    drop(original);
    let cached = lookup(directory.path(), KEY, None, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cached.path, path);
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
    assert_eq!(fs::read(&path).unwrap(), b"complete video");
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    assert_eq!(path.extension().unwrap(), "mp4");
    assert!(
        lookup(directory.path(), OTHER_KEY, None, None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        lookup(&directory.path().join("missing"), KEY, None, None)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn missing_empty_truncated_and_grown_media_are_misses() {
    for replacement in [
        None,
        Some(&b""[..]),
        Some(&b"short"[..]),
        Some(&b"too long video"[..]),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let original = make_media(directory.path(), b"original");
        let media = publish(directory.path(), KEY, &original).await.unwrap();
        if let Some(bytes) = replacement {
            fs::write(&media.path, bytes).unwrap();
        } else {
            fs::remove_file(&media.path).unwrap();
        }
        assert!(
            lookup(directory.path(), KEY, None, None)
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn retention_and_current_size_limit_apply_to_reused_video() {
    let directory = tempfile::tempdir().unwrap();
    let original = make_media(directory.path(), b"video bytes");
    let media = publish(directory.path(), KEY, &original).await.unwrap();
    File::open(&media.path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(7200)))
        .unwrap();
    assert!(
        lookup(directory.path(), KEY, Some(Duration::from_secs(3600)), None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        lookup(directory.path(), KEY, Some(Duration::ZERO), None)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        lookup(directory.path(), KEY, None, None)
            .await
            .unwrap()
            .is_some()
    );
    let error = lookup(directory.path(), KEY, None, Some(3))
        .await
        .unwrap_err();
    let limit = error.downcast_ref::<MediaSizeLimit>().unwrap();
    assert_eq!(limit.observed_bytes, 11);
    assert_eq!(limit.maximum_bytes, 3);
}

#[tokio::test]
async fn malformed_names_unpublished_files_and_nested_media_are_not_reused() {
    let directory = tempfile::tempdir().unwrap();
    for name in [
        format!("linkshownn_video.cache-{KEY}-0.{ID}.mp4"),
        format!("linkshownn_video.cache-{KEY}-01.{ID}.mp4"),
        format!("linkshownn_video.cache-{KEY}-no-size.{ID}.mp4"),
        format!("linkshownn_video.cache-{}-1.{ID}.mp4", KEY.to_uppercase()),
        format!("notes.cache-{KEY}-1.{ID}.mp4"),
        format!("linkshownn_video.cache-{KEY}-1.not-a-uuid.mp4"),
        format!("linkshownn_video.{ID}.mp4"),
    ] {
        fs::write(directory.path().join(name), b"v").unwrap();
    }
    let nested = directory.path().join("nested");
    fs::create_dir(&nested).unwrap();
    let original = make_media(&nested, b"video");
    let _cached = publish(&nested, KEY, &original).await.unwrap();
    assert!(
        lookup(directory.path(), KEY, None, None)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn failed_publication_preserves_existing_cache_and_original_media() {
    let directory = tempfile::tempdir().unwrap();
    let original = make_media(directory.path(), b"original");
    let media = publish(directory.path(), KEY, &original).await.unwrap();
    let outside = tempfile::tempdir().unwrap();
    let invalid = make_media(outside.path(), b"outside");
    assert!(publish(directory.path(), KEY, &invalid).await.is_err());
    assert_eq!(
        lookup(directory.path(), KEY, None, None)
            .await
            .unwrap()
            .unwrap()
            .path,
        media.path
    );
    assert!(invalid.path.exists());
    assert_eq!(fs::read(&media.path).unwrap(), b"original");
    let empty = make_media(directory.path(), b"");
    assert!(publish(directory.path(), OTHER_KEY, &empty).await.is_err());
    assert!(empty.path.exists());
}

#[tokio::test]
async fn newest_complete_video_wins_and_cleanup_respects_sender_leases() {
    let directory = tempfile::tempdir().unwrap();
    let first = make_media(directory.path(), b"first video");
    let first = publish(directory.path(), KEY, &first).await.unwrap();
    File::open(&first.path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(SystemTime::UNIX_EPOCH))
        .unwrap();
    let second = make_media(directory.path(), b"second video");
    let second = publish(directory.path(), KEY, &second).await.unwrap();
    let cached = lookup(directory.path(), KEY, None, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cached.path, second.path);
    assert_eq!(fs::read(&first.path).unwrap(), b"first video");
    assert_eq!(
        cache::cleanup_expired(directory.path(), Duration::from_secs(3600))
            .await
            .unwrap(),
        0
    );
    let first_path = first.path.clone();
    drop(first);
    assert_eq!(
        cache::cleanup_expired(directory.path(), Duration::from_secs(3600))
            .await
            .unwrap(),
        1
    );
    assert!(!first_path.exists());
    assert_eq!(cache::trim_to_limit(directory.path(), 1).await.unwrap(), 0);
    let second_path = second.path.clone();
    drop(second);
    drop(cached);
    assert_eq!(cache::trim_to_limit(directory.path(), 1).await.unwrap(), 1);
    assert!(!second_path.exists());
}

#[tokio::test]
async fn invalid_keys_are_rejected_before_filesystem_access() {
    let directory = tempfile::tempdir().unwrap();
    let media = make_media(directory.path(), b"video");
    let uppercase_key = KEY.to_uppercase();
    for key in ["../outside", "abcd", &uppercase_key] {
        assert!(lookup(directory.path(), key, None, None).await.is_err());
        assert!(publish(directory.path(), key, &media).await.is_err());
    }
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[test]
fn dropping_queued_lookup_and_publication_skips_blocking_work() {
    use std::{future::Future, task::Poll};
    let directory = tempfile::tempdir().unwrap();
    let media = make_media(directory.path(), b"video");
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
        let mut pending_lookup = Box::pin(lookup(directory.path(), KEY, None, None));
        let mut pending_publish = Box::pin(publish(directory.path(), KEY, &media));
        assert!(
            std::future::poll_fn(|cx| Poll::Ready(pending_lookup.as_mut().poll(cx)))
                .await
                .is_pending()
        );
        assert!(
            std::future::poll_fn(|cx| Poll::Ready(pending_publish.as_mut().poll(cx)))
                .await
                .is_pending()
        );
        drop(pending_lookup);
        drop(pending_publish);
        release_tx.send(()).unwrap();
        blocker.await.unwrap();
    });
    drop(runtime);
    assert_eq!(fs::read(&media.path).unwrap(), b"video");
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_are_never_reused_and_alias_directories_work() {
    use std::os::unix::fs::symlink;
    let directory = tempfile::tempdir().unwrap();
    let original = make_media(directory.path(), b"video");
    let alias_root = tempfile::tempdir().unwrap();
    let alias = alias_root.path().join("alias");
    symlink(directory.path(), &alias).unwrap();
    let media = publish(&alias, KEY, &original).await.unwrap();
    assert!(
        lookup(directory.path(), KEY, None, None)
            .await
            .unwrap()
            .is_some()
    );
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("target");
    fs::rename(&media.path, &target).unwrap();
    symlink(&target, &media.path).unwrap();
    assert!(lookup(&alias, KEY, None, None).await.unwrap().is_none());
    assert!(publish(&alias, OTHER_KEY, &media).await.is_err());
    assert_eq!(fs::read(&target).unwrap(), b"video");
}
