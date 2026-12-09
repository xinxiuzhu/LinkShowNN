//! Conservative cleanup of completed media, with process-wide active-file guards.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result};
use tracing::warn;

type ActiveFiles = HashMap<PathBuf, usize>;

fn active_files() -> &'static Mutex<ActiveFiles> {
    static ACTIVE: OnceLock<Mutex<ActiveFiles>> = OnceLock::new();
    ACTIVE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Cleanup and quota passes must use one snapshot at a time. Otherwise two
/// callers could both reclaim the same excess from the same initial total.
fn scan_lock() -> &'static Mutex<()> {
    static SCAN: Mutex<()> = Mutex::new(());
    &SCAN
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Preserve the final filename while resolving aliases in its containing directory.
/// The final file need not exist yet when a download acquires its lease.
fn path_key(path: &Path) -> PathBuf {
    let Some(name) = path.file_name() else {
        return path.to_path_buf();
    };
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    let parent = parent.unwrap_or_else(|| Path::new("."));
    let directory = fs::canonicalize(parent)
        .or_else(|_| std::path::absolute(parent))
        .unwrap_or_else(|_| parent.to_path_buf());
    directory.join(name)
}

/// A lease survives download-manager replacement and remains active until the
/// final Arc clone is released. Independent leases for the same path also count.
#[derive(Debug)]
pub(crate) struct MediaLease {
    key: PathBuf,
}

pub(crate) fn lease(path: &Path) -> Arc<MediaLease> {
    let key = path_key(path);
    *lock(active_files()).entry(key.clone()).or_default() += 1;
    Arc::new(MediaLease { key })
}

impl Drop for MediaLease {
    fn drop(&mut self) {
        let mut active = lock(active_files());
        if let Some(count) = active.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                active.remove(&self.key);
            }
        }
    }
}

/// Dropping an async caller must cancel its detached blocking scan too. Taking
/// this same lock around unlink means cancellation cannot return while a new
/// deletion is still able to begin.
struct CancelOnDrop(Arc<Mutex<bool>>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        *lock(&self.0) = false;
    }
}

pub(crate) async fn cleanup_expired(directory: &Path, max_age: Duration) -> Result<usize> {
    if max_age.is_zero() {
        return Ok(0);
    }
    let directory = directory.to_path_buf();
    let running = Arc::new(Mutex::new(true));
    let _cancel_on_drop = CancelOnDrop(running.clone());
    tokio::task::spawn_blocking(move || {
        cleanup_expired_at(&directory, max_age, SystemTime::now(), &running)
    })
    .await
    .context("media cache cleanup task failed")?
}

fn cleanup_expired_at(
    directory: &Path,
    max_age: Duration,
    now: SystemTime,
    running: &Mutex<bool>,
) -> Result<usize> {
    if max_age.is_zero() || !*lock(running) {
        return Ok(0);
    }
    let _scan = lock(scan_lock());
    if !*lock(running) {
        return Ok(0);
    }
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "failed to read media cache directory {}",
                    directory.display()
                )
            });
        }
    };
    let mut deleted = 0;
    for entry in entries {
        if !*lock(running) {
            break;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                warn!(path = %directory.display(), %error, "media cache entry could not be read");
                continue;
            }
        };
        if !is_owned_filename(&entry.file_name()) {
            continue;
        }
        let path = entry.path();
        let key = path_key(&path);
        // Check metadata after acquiring both guards. A lease cannot be created
        // between the active-file check and deletion; cancellation also waits
        // for this individual deletion rather than allowing the scan to escape.
        let running = lock(running);
        if !*running {
            break;
        }
        let active = lock(active_files());
        if active.contains_key(&key) {
            continue;
        }
        match remove_if_expired(&path, now, max_age) {
            Ok(true) => deleted += 1,
            Ok(false) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                warn!(path = %path.display(), %error, "expired media cache file could not be removed");
            }
        }
    }
    Ok(deleted)
}

/// Reclaim the oldest idle media until the directory is within its byte quota.
/// Active media still contributes to the total, and can temporarily exceed it.
pub(crate) async fn trim_to_limit(directory: &Path, max_bytes: u64) -> Result<usize> {
    if max_bytes == 0 {
        return Ok(0);
    }
    let directory = directory.to_path_buf();
    let running = Arc::new(Mutex::new(true));
    let _cancel_on_drop = CancelOnDrop(running.clone());
    tokio::task::spawn_blocking(move || trim_to_limit_sync(&directory, max_bytes, &running))
        .await
        .context("media cache quota task failed")?
}

struct QuotaCandidate {
    path: PathBuf,
    modified: SystemTime,
}

/// Count each regular media file once, including files with active leases.
fn account_size(sizes: &mut HashMap<PathBuf, u64>, total: &mut u128, path: &Path, size: u64) {
    *total -= u128::from(sizes.insert(path.to_path_buf(), size).unwrap_or_default());
    *total += u128::from(size);
}

fn forget_size(sizes: &mut HashMap<PathBuf, u64>, total: &mut u128, path: &Path) {
    *total -= u128::from(sizes.remove(path).unwrap_or_default());
}

fn trim_to_limit_sync(directory: &Path, max_bytes: u64, running: &Mutex<bool>) -> Result<usize> {
    if max_bytes == 0 || !*lock(running) {
        return Ok(0);
    }
    let _scan = lock(scan_lock());
    if !*lock(running) {
        return Ok(0);
    }
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error).context("failed to read media cache for quota cleanup"),
    };
    let mut sizes = HashMap::new();
    let mut total = 0_u128;
    let mut candidates = Vec::new();
    for entry in entries {
        if !*lock(running) {
            return Ok(0);
        }
        let inspected = (|| -> std::io::Result<()> {
            let entry = entry?;
            if !is_owned_filename(&entry.file_name()) {
                return Ok(());
            }
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)?;
            if metadata.file_type().is_file() {
                account_size(&mut sizes, &mut total, &path, metadata.len());
                candidates.push(QuotaCandidate {
                    path,
                    modified: metadata.modified()?,
                });
            }
            Ok(())
        })();
        if let Err(error) = inspected {
            warn!(path = %directory.display(), %error, "media cache quota entry could not be inspected");
        }
    }
    candidates.sort_by(|left, right| {
        left.modified
            .cmp(&right.modified)
            .then_with(|| left.path.cmp(&right.path))
    });
    let mut deleted = 0;
    for candidate in candidates {
        if total <= u128::from(max_bytes) {
            break;
        }
        let running = lock(running);
        if !*running {
            break;
        }
        let active = lock(active_files());
        if active.contains_key(&path_key(&candidate.path)) {
            continue;
        }
        let removed = (|| -> std::io::Result<bool> {
            let metadata = match fs::symlink_metadata(&candidate.path) {
                Ok(metadata) if metadata.file_type().is_file() => metadata,
                Ok(_) => {
                    forget_size(&mut sizes, &mut total, &candidate.path);
                    return Ok(false);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    forget_size(&mut sizes, &mut total, &candidate.path);
                    return Ok(false);
                }
                Err(error) => return Err(error),
            };
            account_size(&mut sizes, &mut total, &candidate.path, metadata.len());
            // A changed file deserves a fresh age ordering on the next pass.
            if metadata.modified()? != candidate.modified || total <= u128::from(max_bytes) {
                return Ok(false);
            }
            fs::remove_file(&candidate.path)?;
            forget_size(&mut sizes, &mut total, &candidate.path);
            Ok(true)
        })();
        match removed {
            Ok(true) => deleted += 1,
            Ok(false) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                forget_size(&mut sizes, &mut total, &candidate.path);
            }
            Err(error) => {
                warn!(path = %candidate.path.display(), %error, "media cache quota file could not be removed")
            }
        }
    }
    Ok(deleted)
}

#[cfg(test)]
#[path = "cache_quota_tests.rs"]
mod quota_tests;

/// Remove obsolete JSON sidecars without parsing or following their contents.
/// This upgrade cleanup is independent of media retention and capacity settings.
pub(crate) async fn cleanup_legacy_indices(directory: &Path) -> Result<usize> {
    let directory = directory.to_owned();
    let running = Arc::new(Mutex::new(true));
    let _cancel_on_drop = CancelOnDrop(running.clone());
    tokio::task::spawn_blocking(move || {
        let _scan = lock(scan_lock());
        if !*lock(&running) {
            return Ok(0);
        }
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(error.into()),
        };
        let mut deleted = 0;
        for entry in entries {
            if !*lock(&running) {
                break;
            }
            let entry = entry?;
            let name = entry.file_name();
            let key = name.to_str()
                .and_then(|name| name.strip_prefix("linkshownn_cache_"))
                .and_then(|name| name.strip_suffix(".json"));
            if !key.is_some_and(|key| key.len() == 64 && key.bytes().all(|byte|
                byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))) {
                continue;
            }
            let running = lock(&running);
            if !*running {
                break;
            }
            let path = entry.path();
            let active = lock(active_files());
            if active.contains_key(&path_key(&path)) {
                continue;
            }
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.file_type().is_file() => {
                    match fs::remove_file(&path) {
                        Ok(()) => deleted += 1,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
                        Err(error) => warn!(path = %path.display(), %error, "legacy video cache index could not be removed"),
                    }
                }
                Ok(_) => {},
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
                Err(error) => warn!(path = %path.display(), %error, "legacy video cache index could not be inspected"),
            }
        }
        Ok(deleted)
    }).await.context("legacy video cache cleanup task failed")?
}

fn remove_if_expired(path: &Path, now: SystemTime, max_age: Duration) -> std::io::Result<bool> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Ok(false);
    }
    let modified = metadata.modified()?;
    if !matches!(now.duration_since(modified), Ok(age) if age > max_age) {
        return Ok(false);
    }
    fs::remove_file(path)?;
    Ok(true)
}

/// `unique_name` appends a canonical UUID v4 to a sanitized name. Do not claim
/// arbitrary user files in a custom media directory, including temporary files.
pub(super) fn is_owned_filename(name: &std::ffi::OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let Some(base) = [".mp4", ".mp3", ".flac", ".m4a", ".aac", ".ogg", ".wav"]
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))
    else {
        return false;
    };
    let Some((stem, id)) = base.rsplit_once('.') else {
        return false;
    };
    let source_stem = stem
        .split_once(".cache-")
        .map_or(stem, |(source, _)| source);
    if stem.is_empty()
        || !stem
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'))
        || !(stem.starts_with("bilibili_")
            || stem.starts_with("acfun_ac")
            || stem.starts_with("ncm_")
            || stem.starts_with("qqmusic_")
            || matches!(source_stem, "linkshownn_video" | "linkshownn_audio"))
    {
        return false;
    }
    let Ok(id_value) = uuid::Uuid::parse_str(id) else {
        return false;
    };
    id_value.get_version() == Some(uuid::Version::Random)
        && id_value.get_variant() == uuid::Variant::RFC4122
        && id_value.hyphenated().to_string() == id
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{File, FileTimes};

    const ID: &str = "d765d594-621b-4fa7-a7c9-b4e084d663aa";
    const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

    fn filename(stem: &str, extension: &str) -> String {
        format!("bilibili_{stem}.{ID}.{extension}")
    }

    fn write_at(directory: &Path, name: &str, modified: SystemTime) -> PathBuf {
        let path = directory.join(name);
        let file = File::create(&path).unwrap();
        file.set_times(FileTimes::new().set_modified(modified))
            .unwrap();
        path
    }

    fn reference_time() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
    }

    fn scan(directory: &Path, max_age: Duration, now: SystemTime) -> usize {
        cleanup_expired_at(directory, max_age, now, &Mutex::new(true)).unwrap()
    }

    #[test]
    fn cleanup_uses_strict_modified_time_boundary() {
        let directory = tempfile::tempdir().unwrap();
        let now = reference_time();
        let old = write_at(
            directory.path(),
            &filename("old", "mp4"),
            now - MAX_AGE - Duration::from_secs(1),
        );
        let boundary = write_at(
            directory.path(),
            &filename("boundary", "mp3"),
            now - MAX_AGE,
        );
        let recent = write_at(directory.path(), &filename("recent", "mp4"), now);
        let future = write_at(
            directory.path(),
            &filename("future", "mp4"),
            now + Duration::from_secs(1),
        );
        assert_eq!(scan(directory.path(), MAX_AGE, now), 1);
        assert!(!old.exists());
        assert!(boundary.exists());
        assert!(recent.exists());
        assert!(future.exists());
    }

    #[tokio::test]
    async fn zero_disables_cleanup_and_missing_directory_is_ignored() {
        let directory = tempfile::tempdir().unwrap();
        let old = write_at(
            directory.path(),
            &filename("old", "mp4"),
            SystemTime::UNIX_EPOCH,
        );
        assert_eq!(
            cleanup_expired(directory.path(), Duration::ZERO)
                .await
                .unwrap(),
            0
        );
        assert!(old.exists());
        assert_eq!(
            cleanup_expired(&directory.path().join("missing"), MAX_AGE)
                .await
                .unwrap(),
            0
        );
    }

    #[test]
    fn cleanup_removes_only_owned_final_files_without_recursing() {
        let directory = tempfile::tempdir().unwrap();
        let now = reference_time();
        let old = now - MAX_AGE - Duration::from_secs(1);
        let owned = ["mp4", "mp3", "flac", "m4a", "aac", "ogg", "wav"]
            .map(|extension| write_at(directory.path(), &filename("media", extension), old));
        let unrelated = [
            "notes.mp4".to_owned(),
            "notes.flac".to_owned(),
            "notes.m4a".to_owned(),
            format!("unrelated-video.{ID}.mp4"),
            "media.not-a-uuid.mp4".to_owned(),
            "media.d765d594-621b-1fa7-a7c9-b4e084d663aa.mp4".to_owned(),
            "media.d765d594-621b-4fa7-17c9-b4e084d663aa.mp4".to_owned(),
            filename("media", "jpg"),
            filename("media", "thumb.jpg"),
            format!(".{}.video", filename("partial", "mp4")),
            format!(".{}.audio", filename("partial", "mp4")),
        ]
        .map(|name| write_at(directory.path(), &name, old));
        let nested = directory.path().join(filename("directory", "mp4"));
        fs::create_dir(&nested).unwrap();
        let nested_file = write_at(&nested, &filename("nested", "mp4"), old);
        assert_eq!(scan(directory.path(), MAX_AGE, now), owned.len());
        assert!(owned.iter().all(|path| !path.exists()));
        assert!(unrelated.iter().all(|path| path.exists()));
        assert!(nested_file.exists());
    }

    #[test]
    fn leases_protect_clones_and_independent_owners_until_all_are_dropped() {
        let directory = tempfile::tempdir().unwrap();
        let now = reference_time();
        let path = directory.path().join(filename("active", "mp4"));
        let first = lease(&path);
        let first_clone = first.clone();
        let second = lease(&path);
        write_at(
            directory.path(),
            path.file_name().unwrap().to_str().unwrap(),
            now - MAX_AGE - Duration::from_secs(1),
        );
        assert_eq!(scan(directory.path(), MAX_AGE, now), 0);
        drop(first);
        assert_eq!(scan(directory.path(), MAX_AGE, now), 0);
        drop(second);
        assert_eq!(scan(directory.path(), MAX_AGE, now), 0);
        drop(first_clone);
        assert_eq!(scan(directory.path(), MAX_AGE, now), 1);
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_retained_and_directory_aliases_share_leases() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("media");
        fs::create_dir(&directory).unwrap();
        let alias = root.path().join("alias");
        symlink(&directory, &alias).unwrap();
        let now = reference_time();
        let old = now - MAX_AGE - Duration::from_secs(1);
        let target = write_at(root.path(), "outside.mp4", old);
        let link = directory.join(filename("linked", "mp4"));
        symlink(&target, &link).unwrap();
        let path = write_at(&directory, &filename("active", "mp4"), old);
        let active = lease(&alias.join(path.file_name().unwrap()));
        assert_eq!(scan(&directory, MAX_AGE, now), 0);
        assert!(path.exists());
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert!(target.exists());
        drop(active);
        assert_eq!(scan(&alias, MAX_AGE, now), 1);
        assert!(!path.exists());
        assert!(link.exists());
        assert!(target.exists());
    }

    #[test]
    fn dropping_async_cleanup_cancels_a_queued_blocking_scan() {
        use std::{future::Future, task::Poll};

        let directory = tempfile::tempdir().unwrap();
        let path = write_at(
            directory.path(),
            &filename("old", "mp4"),
            SystemTime::UNIX_EPOCH,
        );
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
            let mut cleanup = Box::pin(cleanup_expired(directory.path(), MAX_AGE));
            let state = std::future::poll_fn(|cx| Poll::Ready(cleanup.as_mut().poll(cx))).await;
            assert!(state.is_pending());
            drop(cleanup);
            release_tx.send(()).unwrap();
            blocker.await.unwrap();
        });
        // Runtime shutdown waits for queued blocking tasks, including the scan.
        drop(runtime);
        assert!(path.exists());
    }
}
