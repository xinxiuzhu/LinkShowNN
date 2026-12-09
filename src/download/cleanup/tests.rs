use std::{
    fs::{self, File, FileTimes},
    future::Future,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use nuono_plugin::PluginTaskScope;

use super::CacheCleaner;

const HOUR: Duration = Duration::from_secs(60 * 60);
const MINUTE: Duration = Duration::from_secs(60);
const PERIOD: Duration = Duration::from_secs(24 * 60 * 60);
const SECOND: Duration = Duration::from_secs(1);

fn run_paused(future: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        // A queued barrier below observes all earlier filesystem scans.
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(future);
}

fn old_media(directory: &Path, name: &str) -> PathBuf {
    let path = directory.join(format!(
        "bilibili_{name}.d765d594-621b-4fa7-a7c9-b4e084d663aa.mp4"
    ));
    let file = File::create(&path).unwrap();
    file.set_times(FileTimes::new().set_modified(SystemTime::UNIX_EPOCH))
        .unwrap();
    path
}

fn sized_old_media(directory: &Path, name: &str, size: u64) -> PathBuf {
    let path = old_media(directory, name);
    let file = File::options().write(true).open(&path).unwrap();
    file.set_len(size).unwrap();
    file.set_times(FileTimes::new().set_modified(SystemTime::UNIX_EPOCH))
        .unwrap();
    path
}

async fn drain_scans() {
    // Keep a runnable task while waiting for blocking work, so Tokio cannot
    // auto-advance through future cleanup periods while the filesystem runs.
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    let barrier = tokio::task::spawn_blocking(|| ());
    let deadline = Instant::now() + Duration::from_secs(3);
    while !barrier.is_finished() {
        assert!(Instant::now() < deadline, "filesystem scan did not settle");
        tokio::task::yield_now().await;
    }
    barrier.await.unwrap();
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
}

async fn advance(duration: Duration) {
    tokio::time::advance(duration).await;
    drain_scans().await;
}

#[test]
fn first_cleanup_waits_full_period_and_same_settings_keep_one_original_timer() {
    run_paused(async {
        let directory = tempfile::tempdir().unwrap();
        let old = old_media(directory.path(), "old");
        let tasks = PluginTaskScope::new("cache-cleanup-same-settings");
        let cleaner = CacheCleaner::default();
        cleaner
            .configure(&tasks, directory.path().into(), PERIOD)
            .await
            .unwrap();
        drain_scans().await;
        assert!(
            old.exists(),
            "loading must not immediately delete old files"
        );

        advance(12 * HOUR).await;
        for _ in 0..3 {
            cleaner
                .configure(&tasks, directory.path().into(), PERIOD)
                .await
                .unwrap();
        }
        advance(12 * HOUR - SECOND).await;
        assert!(old.exists());
        advance(SECOND).await;
        assert!(!old.exists(), "unchanged configuration reset the first run");

        let next = old_media(directory.path(), "next");
        advance(12 * HOUR).await;
        assert!(
            next.exists(),
            "unchanged configuration started another timer"
        );
        cleaner.stop().await;
        advance(2 * PERIOD).await;
        assert!(next.exists(), "stop left a duplicate worker running");
        tasks.shutdown().await;
    });
}

#[test]
fn changing_period_cancels_previous_deadline_and_waits_a_full_new_period() {
    run_paused(async {
        let directory = tempfile::tempdir().unwrap();
        let old = old_media(directory.path(), "old");
        let tasks = PluginTaskScope::new("cache-cleanup-period-change");
        let cleaner = CacheCleaner::default();
        cleaner
            .configure(&tasks, directory.path().into(), PERIOD)
            .await
            .unwrap();
        advance(12 * HOUR).await;
        cleaner
            .configure(&tasks, directory.path().into(), 2 * PERIOD)
            .await
            .unwrap();
        advance(12 * HOUR).await;
        assert!(old.exists(), "the old timer survived a period change");
        advance(36 * HOUR - SECOND).await;
        assert!(old.exists());
        advance(SECOND).await;
        assert!(!old.exists());
        cleaner.stop().await;
        tasks.shutdown().await;
    });
}

#[test]
fn changing_directory_stops_cleaning_old_directory_and_restarts_the_period() {
    run_paused(async {
        let old_directory = tempfile::tempdir().unwrap();
        let new_directory = tempfile::tempdir().unwrap();
        let old = old_media(old_directory.path(), "old");
        let new = old_media(new_directory.path(), "new");
        let tasks = PluginTaskScope::new("cache-cleanup-directory-change");
        let cleaner = CacheCleaner::default();
        cleaner
            .configure(&tasks, old_directory.path().into(), PERIOD)
            .await
            .unwrap();
        advance(12 * HOUR).await;
        cleaner
            .configure(&tasks, new_directory.path().into(), PERIOD)
            .await
            .unwrap();
        advance(12 * HOUR).await;
        assert!(old.exists());
        assert!(new.exists());
        advance(12 * HOUR - SECOND).await;
        assert!(new.exists());
        advance(SECOND).await;
        assert!(!new.exists());
        advance(PERIOD).await;
        assert!(old.exists(), "a replaced directory remained under cleanup");
        cleaner.stop().await;
        tasks.shutdown().await;
    });
}

#[test]
fn zero_disables_both_initial_and_existing_workers_until_enabled_again() {
    run_paused(async {
        let directory = tempfile::tempdir().unwrap();
        let old = old_media(directory.path(), "old");
        let tasks = PluginTaskScope::new("cache-cleanup-disabled");
        let cleaner = CacheCleaner::default();
        cleaner
            .configure(&tasks, directory.path().into(), Duration::ZERO)
            .await
            .unwrap();
        advance(2 * PERIOD).await;
        assert!(old.exists());
        cleaner
            .configure(&tasks, directory.path().into(), PERIOD)
            .await
            .unwrap();
        advance(12 * HOUR).await;
        cleaner
            .configure(&tasks, directory.path().into(), Duration::ZERO)
            .await
            .unwrap();
        advance(2 * PERIOD).await;
        assert!(old.exists());

        cleaner
            .configure(&tasks, directory.path().into(), PERIOD)
            .await
            .unwrap();
        advance(PERIOD - SECOND).await;
        assert!(old.exists());
        advance(SECOND).await;
        assert!(!old.exists());
        cleaner.stop().await;
        tasks.shutdown().await;
    });
}

#[test]
fn stop_and_host_shutdown_prevent_cleanup_and_a_new_scope_can_restart_it() {
    run_paused(async {
        let directory = tempfile::tempdir().unwrap();
        let old = old_media(directory.path(), "old");
        let tasks = PluginTaskScope::new("cache-cleanup-stop");
        let cleaner = CacheCleaner::default();
        cleaner
            .configure(&tasks, directory.path().into(), PERIOD)
            .await
            .unwrap();
        advance(12 * HOUR).await;
        cleaner.stop().await;
        advance(2 * PERIOD).await;
        assert!(old.exists());
        cleaner
            .configure(&tasks, directory.path().into(), PERIOD)
            .await
            .unwrap();
        advance(12 * HOUR).await;
        tasks.shutdown().await;
        advance(2 * PERIOD).await;
        assert!(old.exists());
        assert!(
            cleaner
                .configure(&tasks, directory.path().into(), PERIOD)
                .await
                .is_err()
        );

        let restarted = PluginTaskScope::new("cache-cleanup-restarted");
        cleaner
            .configure(&restarted, directory.path().into(), PERIOD)
            .await
            .unwrap();
        advance(PERIOD - SECOND).await;
        assert!(old.exists());
        advance(SECOND).await;
        assert!(!old.exists(), "a completed worker prevented scope restart");
        cleaner.stop().await;
        restarted.shutdown().await;
    });
}

#[test]
fn failed_directory_scan_keeps_the_worker_running_for_the_next_period() {
    run_paused(async {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("media");
        // Reading a regular file as a directory fails on supported platforms.
        fs::write(&directory, b"not a directory").unwrap();
        let tasks = PluginTaskScope::new("cache-cleanup-scan-recovery");
        let cleaner = CacheCleaner::default();
        cleaner
            .configure(&tasks, directory.clone(), PERIOD)
            .await
            .unwrap();
        advance(PERIOD).await;
        fs::remove_file(&directory).unwrap();
        fs::create_dir(&directory).unwrap();
        let old = old_media(&directory, "old");
        advance(PERIOD - SECOND).await;
        assert!(old.exists());
        advance(SECOND).await;
        assert!(!old.exists(), "a scan error stopped later cleanup attempts");
        cleaner.stop().await;
        tasks.shutdown().await;
    });
}

#[test]
fn capacity_only_timer_checks_each_minute_and_preserves_active_or_under_limit_media() {
    run_paused(async {
        let directory = tempfile::tempdir().unwrap();
        let idle = sized_old_media(directory.path(), "idle", 2);
        let active = sized_old_media(directory.path(), "active", 8);
        let lease = crate::download::cache::lease(&active);
        let tasks = PluginTaskScope::new("cache-capacity-active");
        let cleaner = CacheCleaner::default();
        cleaner
            .configure_with_capacity(&tasks, directory.path().into(), Duration::ZERO, 4)
            .await
            .unwrap();
        drain_scans().await;
        advance(MINUTE - SECOND).await;
        assert!(idle.exists());
        assert!(active.exists());
        advance(SECOND).await;
        assert!(
            !idle.exists(),
            "capacity cleanup must run with age cleanup disabled"
        );
        assert!(
            active.exists(),
            "an active file may temporarily exceed the quota"
        );

        drop(lease);
        advance(MINUTE - SECOND).await;
        assert!(active.exists());
        advance(SECOND).await;
        assert!(
            !active.exists(),
            "the next pass must revisit newly idle media"
        );

        let retained = sized_old_media(directory.path(), "under-limit", 2);
        advance(2 * MINUTE).await;
        assert!(
            retained.exists(),
            "capacity checks must not implicitly enable age expiry"
        );
        cleaner.stop().await;
        tasks.shutdown().await;
    });
}

#[test]
fn capacity_ticks_do_not_reset_the_age_cleanup_deadline() {
    run_paused(async {
        let directory = tempfile::tempdir().unwrap();
        let old = sized_old_media(directory.path(), "old-under-limit", 2);
        let tasks = PluginTaskScope::new("cache-capacity-age-independent");
        let cleaner = CacheCleaner::default();
        cleaner
            .configure_with_capacity(&tasks, directory.path().into(), HOUR, 4)
            .await
            .unwrap();
        drain_scans().await;
        advance(MINUTE).await;
        assert!(
            old.exists(),
            "a capacity tick must not run age expiry early"
        );
        advance(HOUR - MINUTE - SECOND).await;
        assert!(old.exists());
        advance(SECOND).await;
        assert!(
            !old.exists(),
            "capacity ticks must not postpone the age deadline"
        );
        cleaner.stop().await;
        tasks.shutdown().await;
    });
}

#[test]
fn zero_capacity_stops_a_capacity_only_worker_and_reenabling_waits_a_full_minute() {
    run_paused(async {
        let directory = tempfile::tempdir().unwrap();
        let old = sized_old_media(directory.path(), "over-limit", 8);
        let tasks = PluginTaskScope::new("cache-capacity-disabled");
        let cleaner = CacheCleaner::default();
        cleaner
            .configure_with_capacity(&tasks, directory.path().into(), Duration::ZERO, 4)
            .await
            .unwrap();
        drain_scans().await;
        advance(30 * SECOND).await;
        cleaner
            .configure_with_capacity(&tasks, directory.path().into(), Duration::ZERO, 0)
            .await
            .unwrap();
        assert_eq!(cleaner.capacity_limit().await, None);
        advance(2 * MINUTE).await;
        assert!(
            old.exists(),
            "disabling both policies must stop the existing worker"
        );

        cleaner
            .configure_with_capacity(&tasks, directory.path().into(), Duration::ZERO, 4)
            .await
            .unwrap();
        drain_scans().await;
        advance(MINUTE - SECOND).await;
        assert!(old.exists());
        advance(SECOND).await;
        assert!(!old.exists());
        cleaner.stop().await;
        tasks.shutdown().await;
    });
}

#[test]
fn capacity_limit_and_directory_changes_restart_the_worker_without_leaving_old_timers() {
    run_paused(async {
        let previous = tempfile::tempdir().unwrap();
        let next = tempfile::tempdir().unwrap();
        let old = sized_old_media(previous.path(), "old-limit", 8);
        let tasks = PluginTaskScope::new("cache-capacity-reconfigured");
        let cleaner = CacheCleaner::default();
        cleaner
            .configure_with_capacity(&tasks, previous.path().into(), Duration::ZERO, 4)
            .await
            .unwrap();
        drain_scans().await;
        advance(30 * SECOND).await;
        cleaner
            .configure_with_capacity(&tasks, previous.path().into(), Duration::ZERO, 2)
            .await
            .unwrap();
        drain_scans().await;
        assert_eq!(cleaner.capacity_limit().await, Some(2));
        advance(30 * SECOND).await;
        assert!(
            old.exists(),
            "the previous capacity deadline must be cancelled"
        );
        advance(29 * SECOND).await;
        assert!(old.exists());
        advance(SECOND).await;
        assert!(!old.exists());

        let old = sized_old_media(previous.path(), "previous-directory", 8);
        let new = sized_old_media(next.path(), "current-directory", 8);
        advance(30 * SECOND).await;
        cleaner
            .configure_with_capacity(&tasks, next.path().into(), Duration::ZERO, 2)
            .await
            .unwrap();
        drain_scans().await;
        advance(30 * SECOND).await;
        assert!(old.exists());
        assert!(new.exists());
        advance(29 * SECOND).await;
        assert!(new.exists());
        advance(SECOND).await;
        assert!(!new.exists());
        advance(MINUTE).await;
        assert!(
            old.exists(),
            "directory replacement left the old worker running"
        );
        cleaner.stop().await;
        tasks.shutdown().await;
    });
}

#[tokio::test]
async fn loading_removes_only_legacy_json_indices_even_with_media_cleanup_disabled() {
    let directory = tempfile::tempdir().unwrap();
    let key = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let name = format!("linkshownn_cache_{key}.json");
    let index = directory.path().join(&name);
    fs::write(&index, b"old index; its contents are never followed").unwrap();
    let video = old_media(directory.path(), "retained");
    let unrelated = directory.path().join("notes.json");
    fs::write(&unrelated, b"user data").unwrap();
    let invalid = directory.path().join("linkshownn_cache_unknown.json");
    fs::write(&invalid, b"user data").unwrap();
    let nested = directory.path().join("nested");
    fs::create_dir(&nested).unwrap();
    let nested_index = nested.join(&name);
    fs::write(&nested_index, b"nested").unwrap();
    let fake_directory = directory
        .path()
        .join(format!("linkshownn_cache_{}.json", "a".repeat(64)));
    fs::create_dir(&fake_directory).unwrap();
    #[cfg(unix)]
    let symbolic_index = {
        let path = directory
            .path()
            .join(format!("linkshownn_cache_{}.json", "b".repeat(64)));
        std::os::unix::fs::symlink(&unrelated, &path).unwrap();
        path
    };
    let tasks = PluginTaskScope::new("cache-legacy-index-removal");
    let cleaner = CacheCleaner::default();
    cleaner
        .configure_with_capacity(&tasks, directory.path().into(), Duration::ZERO, 0)
        .await
        .unwrap();
    assert!(!index.exists());
    assert!(video.exists());
    assert!(unrelated.exists());
    assert!(invalid.exists());
    assert!(nested_index.exists());
    assert!(fake_directory.is_dir());
    #[cfg(unix)]
    assert!(fs::symlink_metadata(symbolic_index).unwrap().is_symlink());
    assert!(cleaner.settings().await.is_none());
    tasks.shutdown().await;
}
