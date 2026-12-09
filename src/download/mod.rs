//! 媒体下载：候选模型、下载执行与卡片优先的后台调度。

pub(crate) mod cache;
mod cleanup;
pub(crate) mod gallery;
mod gallery_gif;
mod hls;
pub(crate) mod images;
mod manager;
pub mod model;
mod reuse;
pub mod task;
pub(crate) mod video_store;

pub(crate) use cleanup::CacheCleaner;
pub use manager::{DownloadManager, DownloadReservation};
pub(crate) use manager::{DownloadQueueFull, MediaSizeLimit};
pub use model::{DownloadCandidate, DownloadFormat, Downloaded, MediaKind, SkipReason};
