//! One host-managed timer for the current media directory and retention period.

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Result, ensure};
use nuono_plugin::PluginTaskScope;
use tokio::sync::{Mutex, Notify, oneshot};

use super::cache::{cleanup_expired, cleanup_legacy_indices, trim_to_limit};

const CAPACITY_INTERVAL: Duration = Duration::from_secs(60);

struct Worker {
    directory: PathBuf,
    period: Duration,
    max_bytes: u64,
    wake: Arc<Notify>,
    cancel: oneshot::Sender<()>,
    finished: oneshot::Receiver<()>,
}

impl Worker {
    async fn stop(self) {
        let _ = self.cancel.send(());
        let _ = self.finished.await;
    }
}

struct Completion(Option<oneshot::Sender<()>>);

impl Drop for Completion {
    fn drop(&mut self) {
        if let Some(done) = self.0.take() {
            let _ = done.send(());
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct CacheCleaner {
    worker: Arc<Mutex<Option<Worker>>>,
}

impl CacheCleaner {
    pub(crate) async fn configure_with_capacity(
        &self,
        tasks: &PluginTaskScope,
        directory: PathBuf,
        period: Duration,
        max_bytes: u64,
    ) -> Result<()> {
        let mut worker = self.worker.lock().await;
        ensure!(!tasks.is_closed(), "cache cleanup task scope is closed");
        if worker.as_ref().is_some_and(|current| {
            current.directory == directory
                && current.period == period
                && current.max_bytes == max_bytes
                && !current.cancel.is_closed()
        }) {
            return Ok(());
        }
        let first_run = tokio::time::Instant::now()
            .checked_add(period)
            .ok_or_else(|| anyhow::anyhow!("cache cleanup interval is too large"))?;
        if let Some(previous) = worker.take() {
            previous.stop().await;
        }
        match cleanup_legacy_indices(&directory).await {
            Ok(0) => {}
            Ok(removed) => tracing::info!(removed, "legacy video cache indices removed"),
            Err(error) => tracing::warn!(%error, "legacy video cache index cleanup failed"),
        }
        if period.is_zero() && max_bytes == 0 {
            return Ok(());
        }
        let (cancel, mut cancelled) = oneshot::channel();
        let (done, finished) = oneshot::channel();
        let completion = Completion(Some(done));
        let output_dir = directory.clone();
        let wake = Arc::new(Notify::new());
        let requested = wake.clone();
        ensure!(
            tasks.try_spawn("media-cache-cleanup", async move {
                // This outer guard outlives the scan future, including when the
                // host aborts the worker. stop() waits for cancellation to finish.
                let _completion = completion;
                let mut age_timer = (!period.is_zero()).then(|| {
                    let mut timer = tokio::time::interval_at(first_run, period);
                    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    timer
                });
                let mut capacity_timer = (max_bytes > 0).then(|| {
                    let mut timer = tokio::time::interval_at(
                        tokio::time::Instant::now() + CAPACITY_INTERVAL,
                        CAPACITY_INTERVAL,
                    );
                    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    timer
                });
                loop {
                    let by_age = tokio::select! {
                        biased;
                        _ = &mut cancelled => break,
                        _ = next_tick(&mut age_timer) => true,
                        _ = next_tick(&mut capacity_timer) => false,
                        _ = requested.notified(), if max_bytes > 0 => false,
                    };
                    let scan = async {
                        if by_age {
                            cleanup_expired(&output_dir, period).await
                        } else {
                            trim_to_limit(&output_dir, max_bytes).await
                        }
                    };
                    let result = tokio::select! {
                        biased;
                        _ = &mut cancelled => break,
                        result = scan => result,
                    };
                    match result {
                        Ok(0) => {}
                        Ok(removed) => tracing::info!(removed, "media cache files removed"),
                        Err(error) => tracing::warn!(%error, "media cache cleanup failed"),
                    }
                }
            }),
            "cache cleanup task scope is closed"
        );
        *worker = Some(Worker {
            directory,
            period,
            max_bytes,
            wake,
            cancel,
            finished,
        });
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn configure(
        &self,
        tasks: &PluginTaskScope,
        directory: PathBuf,
        period: Duration,
    ) -> Result<()> {
        self.configure_with_capacity(tasks, directory, period, 0)
            .await
    }

    pub(crate) async fn stop(&self) {
        if let Some(worker) = self.worker.lock().await.take() {
            worker.stop().await;
        }
    }

    /// Request completions coalesce into the configured worker, so a settings
    /// change cancels every scan still using the previous capacity or directory.
    pub(crate) async fn request_capacity_check(&self) {
        if let Some(worker) = self.worker.lock().await.as_ref()
            && worker.max_bytes > 0
        {
            worker.wake.notify_one();
        }
    }

    #[cfg(test)]
    pub(crate) async fn settings(&self) -> Option<(PathBuf, Duration)> {
        self.worker
            .lock()
            .await
            .as_ref()
            .map(|worker| (worker.directory.clone(), worker.period))
    }

    #[cfg(test)]
    pub(crate) async fn capacity_limit(&self) -> Option<u64> {
        self.worker
            .lock()
            .await
            .as_ref()
            .map(|worker| worker.max_bytes)
    }
}

async fn next_tick(timer: &mut Option<tokio::time::Interval>) {
    if let Some(timer) = timer {
        timer.tick().await;
    } else {
        std::future::pending::<()>().await;
    }
}

#[cfg(test)]
mod tests;
