//! Video-only persistent cache. The completed filename carries its key and size;
//! unique paths keep refreshes from overwriting a video still being sent.

use std::{
    ffi::OsStr,
    fs::{self, File, Metadata},
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, ensure};

use crate::download::{Downloaded, MediaSizeLimit, cache};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Blocking tasks cannot be aborted by dropping a JoinHandle. The async owner
/// therefore cancels their queued work and directory scan explicitly. Final
/// file publication holds the same lock, so dropping the owner waits for any
/// already-started atomic rename and prevents a later rename from beginning.
struct CancelOnDrop(Arc<Mutex<bool>>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        *lock(&self.0) = false;
    }
}

fn ensure_running(running: &Mutex<bool>) -> Result<()> {
    ensure!(*lock(running), "video cache operation cancelled");
    Ok(())
}

async fn run_cancellable<T, F>(description: &'static str, operation: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce(&Mutex<bool>) -> Result<T> + Send + 'static,
{
    let running = Arc::new(Mutex::new(true));
    let _cancel_on_drop = CancelOnDrop(running.clone());
    tokio::task::spawn_blocking(move || {
        // A cancelled task which was waiting for a blocking worker must not
        // even enter the filesystem operation or retain further media leases.
        ensure_running(&running)?;
        operation(&running)
    })
    .await
    .context(description)?
}

fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The UUID is still checked by the ordinary media ownership rule.
fn cache_identity(name: &OsStr) -> Option<(&str, u64)> {
    if !cache::is_owned_filename(name) {
        return None;
    }
    let (stem, _) = name.to_str()?.strip_suffix(".mp4")?.rsplit_once('.')?;
    let (_, tag) = stem.rsplit_once(".cache-")?;
    let (key, size) = tag.split_once('-')?;
    let bytes = size.parse::<u64>().ok()?;
    (is_digest(key) && bytes > 0 && bytes.to_string() == size).then_some((key, bytes))
}

fn regular_metadata(path: &Path) -> Option<Metadata> {
    let metadata = fs::symlink_metadata(path).ok()?;
    metadata.file_type().is_file().then_some(metadata)
}

/// Compare the open handle with the path again, rejecting replacement during
/// verification. On Unix the device/inode check also detects a same-size rename.
fn same_file(left: &Metadata, right: &Metadata) -> bool {
    if left.len() != right.len() || left.modified().ok() != right.modified().ok() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if left.dev() != right.dev() || left.ino() != right.ino() {
            return false;
        }
    }
    true
}

pub(crate) async fn lookup(
    directory: &Path,
    key: &str,
    max_age: Option<Duration>,
    max_bytes: Option<u64>,
) -> Result<Option<Downloaded>> {
    ensure!(
        is_digest(key),
        "video cache key must be a lowercase SHA-256 digest"
    );
    let directory = directory.to_owned();
    let key = key.to_owned();
    run_cancellable("video cache lookup task failed", move |running| {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let now = SystemTime::now();
        let mut newest: Option<(SystemTime, Downloaded)> = None;
        for entry in entries {
            ensure_running(running)?;
            let entry = entry?;
            let name = entry.file_name();
            let Some((cached_key, size)) = cache_identity(&name) else {
                continue;
            };
            if cached_key != key {
                continue;
            }
            // Lease before inspecting so cleanup cannot remove a chosen file.
            let media = Downloaded::new(entry.path());
            let Some(initial) = regular_metadata(&media.path) else {
                continue;
            };
            if initial.len() != size {
                continue;
            }
            let Ok(modified) = initial.modified() else {
                continue;
            };
            if let Some(max_age) = max_age.filter(|age| !age.is_zero())
                && matches!(now.duration_since(modified), Ok(age) if age > max_age)
            {
                continue;
            }
            let Ok(file) = File::open(&media.path) else {
                continue;
            };
            if !file
                .metadata()
                .is_ok_and(|current| same_file(&initial, &current))
                || !regular_metadata(&media.path)
                    .is_some_and(|current| same_file(&initial, &current))
            {
                continue;
            }
            if newest.as_ref().is_none_or(|(time, _)| modified > *time) {
                newest = Some((modified, media));
            }
        }
        let Some((_, media)) = newest else {
            return Ok(None);
        };
        if let Some(maximum_bytes) = max_bytes {
            let observed_bytes = fs::symlink_metadata(&media.path)?.len();
            if observed_bytes > maximum_bytes {
                return Err(MediaSizeLimit {
                    observed_bytes,
                    maximum_bytes,
                }
                .into());
            }
        }
        Ok(Some(media))
    })
    .await
}

/// Only completed downloads receive a cache filename. A failed rename leaves
/// the original video available for this request's normal send.
pub(crate) async fn publish(directory: &Path, key: &str, media: &Downloaded) -> Result<Downloaded> {
    ensure!(
        is_digest(key),
        "video cache key must be a lowercase SHA-256 digest"
    );
    let directory = directory.to_owned();
    let key = key.to_owned();
    let media = media.clone();
    run_cancellable("video cache publication task failed", move |running| {
        let name = media.path.file_name().context("video has no filename")?;
        ensure!(
            cache::is_owned_filename(name),
            "video filename is not owned by LinkShowNN"
        );
        ensure!(cache_identity(name).is_none(), "video is already cached");
        let (stem, _) = name
            .to_str()
            .and_then(|name| name.strip_suffix(".mp4"))
            .and_then(|name| name.rsplit_once('.'))
            .context("cache media must be an MP4")?;
        ensure!(
            fs::canonicalize(media.path.parent().context("media has no parent")?)?
                == fs::canonicalize(&directory)?,
            "video cache media must be inside its cache directory"
        );
        let initial =
            regular_metadata(&media.path).context("video cache media is not a regular file")?;
        ensure!(initial.len() > 0, "video cache media is empty");
        let path = directory.join(format!(
            "{stem}.cache-{key}-{}.{}.mp4",
            initial.len(),
            uuid::Uuid::new_v4()
        ));
        ensure!(
            path.file_name().unwrap().len() <= 255,
            "video cache filename is too long"
        );
        let mut cached = Downloaded::new(path);
        cached.primary_source = media.primary_source;
        // Cancellation and rename share a lock. Both paths have leases until
        // the new path is returned, including through a directory alias.
        let running = lock(running);
        ensure!(*running, "video cache operation cancelled");
        ensure!(
            regular_metadata(&media.path).is_some_and(|current| same_file(&initial, &current)),
            "video cache media changed before publication"
        );
        fs::rename(&media.path, &cached.path)?;
        Ok(cached)
    })
    .await
}

#[cfg(test)]
#[path = "video_store/tests.rs"]
mod tests;
