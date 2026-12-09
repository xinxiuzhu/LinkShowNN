//! Disk identities and bounded, cancellation-safe sharing of in-flight videos.
//!
//! The registry holds only Weak references. A shared future runs while callers
//! poll it; cancelling one waiter leaves the others running, and dropping the
//! last waiter drops the HTTP/FFmpeg future and its temporary-file guards.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
};

use anyhow::{Result, ensure};
use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use sha2::{Digest, Sha256};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::download::model::Reuse;
use crate::download::{
    DownloadCandidate, DownloadFormat, DownloadManager, Downloaded, MediaKind, MediaSizeLimit,
};

const MAX_SHARED_WAITERS: usize = 128;
type SharedResult = std::result::Result<Downloaded, SharedFailure>;

#[derive(Clone)]
enum SharedFailure {
    Size { observed: u64, maximum: u64 },
    QueueFull,
    Other(Arc<str>),
}

impl SharedFailure {
    fn capture(error: anyhow::Error) -> Self {
        if let Some(limit) = error.downcast_ref::<MediaSizeLimit>() {
            Self::Size {
                observed: limit.observed_bytes,
                maximum: limit.maximum_bytes,
            }
        } else if error.is::<crate::download::DownloadQueueFull>() {
            Self::QueueFull
        } else {
            Self::Other(format!("{error:#}").into())
        }
    }

    fn into_error(self) -> anyhow::Error {
        match self {
            Self::Size { observed, maximum } => MediaSizeLimit {
                observed_bytes: observed,
                maximum_bytes: maximum,
            }
            .into(),
            Self::Other(message) => anyhow::anyhow!(message.to_string()),
            Self::QueueFull => crate::download::DownloadQueueFull.into(),
        }
    }
}

struct Flight {
    future: Shared<BoxFuture<'static, SharedResult>>,
    waiters: Arc<Semaphore>,
}

type Flights = HashMap<(PathBuf, String), Weak<Flight>>;

fn flights() -> &'static Mutex<Flights> {
    static FLIGHTS: OnceLock<Mutex<Flights>> = OnceLock::new();
    FLIGHTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn digest(value: &impl serde::Serialize) -> String {
    // Only typed strings, options and integers are serialized here.
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(value).expect("cache key is serializable"))
    )
}

pub(super) fn cache_key(candidate: &DownloadCandidate) -> Option<String> {
    if candidate.kind != MediaKind::Video {
        return None;
    }
    let identity = match &candidate.cache_identity {
        Some(identity) => serde_json::json!({"verified": identity}),
        None => serde_json::json!({
            "exact_source": candidate.url.trim(),
            "audio": candidate.audio_url,
            "referer": candidate.referer,
        }),
    };
    // HLS without a known duration is validated against this bound at download
    // time. A prior larger policy must not bypass a subsequently smaller one.
    let format = match candidate.format {
        DownloadFormat::Direct => serde_json::json!(["direct"]),
        DownloadFormat::Hls { maximum_duration } => serde_json::json!(["hls", maximum_duration]),
    };
    Some(digest(&(
        "linkshownn-video-v1",
        identity,
        format,
        candidate.audio_url.is_some(),
    )))
}

fn directory_key(directory: &Path) -> PathBuf {
    // Resolve the nearest existing ancestor too, so the first request before
    // mkdir and subsequent requests through a directory alias use the same key.
    for ancestor in directory.ancestors() {
        if let Ok(resolved) = std::fs::canonicalize(ancestor) {
            return resolved.join(directory.strip_prefix(ancestor).unwrap());
        }
    }
    directory.to_path_buf()
}

pub(super) struct SharedReservation {
    flight: Arc<Flight>,
    _waiter: OwnedSemaphorePermit,
    request: DownloadCandidate,
    joined: bool,
}

pub(super) fn reserve(
    manager: &DownloadManager,
    candidate: &DownloadCandidate,
) -> Option<SharedReservation> {
    let key = cache_key(candidate)?;
    // A waiter cannot inherit a looser size/expiry policy or another fallback
    // list. The primary disk identity remains independent of transient backups.
    let fallback_policy = (!candidate.equivalent_fallbacks).then_some(&candidate.fallback_urls);
    let flight_key = digest(&(
        &key,
        fallback_policy,
        candidate.equivalent_fallbacks,
        manager.maximum_bytes(),
        manager.cache_max_age().map(|age| age.as_secs()),
    ));
    let registry_key = (directory_key(manager.media_dir()), flight_key);
    let mut registry = flights().lock().unwrap_or_else(|p| p.into_inner());
    registry.retain(|_, flight| flight.strong_count() > 0);
    if let Some(flight) = registry.get(&registry_key).and_then(Weak::upgrade)
        && flight.future.peek().is_none()
    {
        let waiter = flight.waiters.clone().try_acquire_owned().ok()?;
        return Some(SharedReservation {
            flight,
            _waiter: waiter,
            request: candidate.clone(),
            joined: true,
        });
    }
    // Cache lookup has its own bound. A full network queue must not
    // reject a local hit, and a miss releases this permit before downloading.
    let check = manager.reserve_cache_check()?;
    let owner = manager.clone();
    let request = candidate.clone();
    let future = async move {
        owner
            .download_cached(&request, &key, check)
            .await
            .map_err(SharedFailure::capture)
    }
    .boxed()
    .shared();
    let flight = Arc::new(Flight {
        future,
        waiters: Arc::new(Semaphore::new(MAX_SHARED_WAITERS)),
    });
    let waiter = flight.waiters.clone().try_acquire_owned().ok()?;
    registry.insert(registry_key, Arc::downgrade(&flight));
    Some(SharedReservation {
        flight,
        _waiter: waiter,
        request: candidate.clone(),
        joined: false,
    })
}

impl SharedReservation {
    pub(super) async fn download(self, candidate: &DownloadCandidate) -> Result<Downloaded> {
        ensure!(
            &self.request == candidate,
            "download candidate changed after reservation"
        );
        let mut media = self
            .flight
            .future
            .clone()
            .await
            .map_err(SharedFailure::into_error)?;
        if self.joined {
            media.reuse = Reuse::Shared;
        }
        Ok(media)
    }
}
