//! Hot configuration changes use in-memory sessions and task scopes only.
//! No host, runtime database, QR client, or real platform request is loaded.

use super::*;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use nuono_host_ext::BusinessGate;
use nuono_plugin::PluginTaskScope;
use serde_json::{Value, json};
use tokio::sync::oneshot;

struct Fixture {
    plugin: MountedLinkShowNN,
    config_handle: nuono_plugin::PluginConfigHandle,
    tasks: Arc<PluginTaskScope>,
    directory: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self::with_gate(BusinessGate::running())
    }

    fn with_gate(gate: BusinessGate) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let config = ResolverConfig {
            render_cards: false,
            live_enabled: false,
            concurrent_limit: 2,
            download_concurrent_limit: 1,
            download_queue_limit: 1,
            media_output_dir: directory.path().join("old-media").display().to_string(),
            ..ResolverConfig::default()
        };
        let config_handle = nuono_plugin::PluginConfigHandle::for_plugin(
            "LinkShowNN",
            serde_json::to_value(&config).unwrap(),
        );
        let live_config = LiveConfig::<ResolverConfig>::default();
        live_config.bind_handle(config_handle.clone()).unwrap();
        let tasks = Arc::new(PluginTaskScope::new("hot-config-fixture").with_business_gate(gate));
        let downloads = DownloadManager::new(
            None,
            config.download_concurrent_limit,
            config.download_queue_limit,
            config.video_max_mb,
            config.resolve_media_dir(directory.path()),
        )
        .unwrap();
        let state = Arc::new(std::sync::Mutex::new(crate::runtime::state::RuntimeState {
            parser: Some(ParserManager::new(config.clone()).unwrap()),
            tasks: Some(tasks.clone()),
            downloads: Some(downloads),
            media_delivery_slots: Some(Arc::new(Semaphore::new(1))),
            live_config: live_config.clone(),
            config,
            ..Default::default()
        }));
        let plugin = MountedLinkShowNN {
            state,
            live_config,
            limiter: Arc::new(Semaphore::new(2)),
            running: false,
            data_dir: directory.path().to_path_buf(),
        };
        Self {
            plugin,
            config_handle,
            tasks,
            directory,
        }
    }

    fn config(&self) -> Value {
        serde_json::to_value(&self.plugin.state.lock().unwrap().config).unwrap()
    }

    async fn cleanup(mut self) {
        self.plugin.on_unload().await.unwrap();
        assert!(self.tasks.is_closed());
    }
}

async fn bounded<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(3), future)
        .await
        .expect("hot configuration fixture stalled")
}

struct DropSignal(Arc<AtomicBool>);

#[tokio::test]
async fn cache_cleanup_follows_live_config_and_stops_without_closing_other_tasks() {
    let mut fixture = Fixture::new();
    fixture.plugin.on_enable().await.unwrap();
    let cleaner = fixture.plugin.state.lock().unwrap().cache_cleaner.clone();
    assert_eq!(
        cleaner.settings().await,
        Some((
            fixture.directory.path().join("old-media"),
            Duration::from_secs(24 * 3600)
        ))
    );

    let new_directory = fixture.directory.path().join("new-media");
    let mut config = fixture.config();
    config["cache_cleanup_hours"] = json!(48);
    config["media_output_dir"] = json!(new_directory);
    bounded(fixture.plugin.on_config_changed(&config))
        .await
        .unwrap();
    let expected = Some((new_directory.clone(), Duration::from_secs(48 * 3600)));
    assert_eq!(cleaner.settings().await, expected);

    let mut invalid = config.clone();
    invalid["cache_cleanup_hours"] = json!(-1);
    invalid["media_output_dir"] = json!("/must-not-be-published");
    assert!(fixture.plugin.on_config_changed(&invalid).await.is_err());
    assert_eq!(cleaner.settings().await, expected);

    config["cache_cleanup_hours"] = json!(0);
    bounded(fixture.plugin.on_config_changed(&config))
        .await
        .unwrap();
    assert_eq!(
        cleaner.settings().await,
        Some((new_directory.clone(), Duration::ZERO))
    );
    assert_eq!(cleaner.capacity_limit().await, Some(2048 * 1024 * 1024));
    config["cache_max_mb"] = json!(0);
    bounded(fixture.plugin.on_config_changed(&config))
        .await
        .unwrap();
    assert_eq!(cleaner.settings().await, None);
    assert!(!fixture.tasks.is_closed());
    config["cache_cleanup_hours"] = json!(1);
    config["cache_max_mb"] = json!(512);
    bounded(fixture.plugin.on_config_changed(&config))
        .await
        .unwrap();
    assert_eq!(
        cleaner.settings().await,
        Some((new_directory, Duration::from_secs(3600)))
    );
    assert_eq!(cleaner.capacity_limit().await, Some(512 * 1024 * 1024));
    bounded(fixture.plugin.on_disable()).await.unwrap();
    assert_eq!(cleaner.settings().await, None);
    assert!(fixture.tasks.is_closed());
    fixture.cleanup().await;
}

#[tokio::test]
async fn automatic_listener_and_prefixed_parser_share_business_gates_without_network() {
    let mut fixture = Fixture::new();
    let mut config = fixture.config();
    config["blocked_keywords"] = json!(["fixture"]);
    fixture.config_handle.publish(config.clone());
    fixture.plugin.on_config_changed(&config).await.unwrap();
    let descriptor = LinkShowNN.describe();
    let listener = descriptor.message_listener.clone().unwrap();
    assert_eq!(
        descriptor.effective_service_policy().auto_listen_enabled,
        Some(true)
    );
    for raw in [
        json!({"post_type":"message","raw_message":"https://b23.tv/fixture"}),
        json!({"post_type":"message","raw_message":"[分享卡片]","message":[
            {"type":"json","data":{"meta":{"detail_1":{"qqdocurl":"https://b23.tv/fixture"}}}}
        ]}),
    ] {
        let event = Event::new(&raw);
        assert!(listener.matches(&event));
        assert!(matches!(
            fixture.plugin.on_message_listen(&event).await.unwrap(),
            PluginResponse::Stop
        ));
    }
    let raw = json!({"post_type":"message","raw_message":"urlhttps://b23.tv/fixture"});
    let event = Event::new(&raw).with_command_context("url", "https://b23.tv/fixture");
    assert!(matches!(
        fixture.plugin.on_event(&event).await.unwrap(),
        PluginResponse::Stop
    ));
    assert_eq!(fixture.plugin.state.lock().unwrap().metrics.blocked, 3);
    assert_eq!(
        fixture.plugin.state.lock().unwrap().metrics.attempts,
        0,
        "拒绝必须发生在网络请求前"
    );
    fixture.cleanup().await;
}

impl Drop for DropSignal {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn published_config_rebuilds_resources_without_interrupting_the_task_scope() {
    let mut fixture = Fixture::new();
    let dropped = Arc::new(AtomicBool::new(false));
    let marker = DropSignal(dropped.clone());
    let (started, running) = oneshot::channel();
    assert!(fixture.tasks.try_spawn("ongoing-fixture-task", async move {
        let _marker = marker;
        let _ = started.send(());
        std::future::pending::<()>().await;
    }));
    bounded(running).await.unwrap();
    let (old_download, slots) = {
        let state = fixture.plugin.state.lock().unwrap();
        (
            state.downloads.as_ref().unwrap().clone(),
            state.media_delivery_slots.clone().unwrap(),
        )
    };
    let old_reservation = old_download.try_reserve().unwrap();
    let occupied_slot = slots.acquire().await.unwrap();
    let old_limiter = fixture.plugin.limiter.clone();
    let media_dir = fixture.directory.path().join("new-media");
    let mut updated = fixture.config();
    for (key, value) in [
        ("enable_media_download", json!(true)),
        ("video_duration_maximum", json!(60)),
        ("video_max_mb", json!(1)),
        ("media_transport", json!("local")),
        ("media_output_dir", json!(media_dir)),
        ("concurrent_limit", json!(7)),
        ("download_concurrent_limit", json!(2)),
        ("download_queue_limit", json!(3)),
        ("render_cards", json!(true)),
        ("show_comments", json!(false)),
        ("bili_quality", json!("480P")),
    ] {
        updated[key] = value;
    }
    fixture.plugin.on_config_changed(&updated).await.unwrap();
    let (config, downloads) = {
        let state = fixture.plugin.state.lock().unwrap();
        assert!(Arc::ptr_eq(state.tasks.as_ref().unwrap(), &fixture.tasks));
        assert!(Arc::ptr_eq(
            state.media_delivery_slots.as_ref().unwrap(),
            &slots
        ));
        assert!(
            state
                .renderer
                .as_ref()
                .is_some_and(|renderer| !renderer.is_closed())
        );
        (
            state.config.clone(),
            state.downloads.as_ref().unwrap().clone(),
        )
    };
    assert!(config.enable_media_download);
    assert_eq!(config.video_duration_maximum, 60);
    assert_eq!(config.video_max_mb, 1);
    assert_eq!(config.media_transport, "local");
    assert_eq!(
        config.resolve_media_dir(fixture.directory.path()),
        media_dir
    );
    assert!(!config.show_comments);
    assert_eq!(config.bili_quality, "480P");
    assert_eq!(config.download_concurrent_limit, 2);
    assert_eq!(fixture.plugin.limiter.available_permits(), 7);
    assert!(!Arc::ptr_eq(&old_limiter, &fixture.plugin.limiter));
    assert!(
        !old_limiter.is_closed(),
        "accepted requests may finish using their old snapshot"
    );
    let reservations = (0..3)
        .map(|_| downloads.try_reserve().expect("new queue permits new work"))
        .collect::<Vec<_>>();
    assert!(downloads.try_reserve().is_none());
    assert!(
        old_download.try_reserve().is_none(),
        "old in-flight download remains owned"
    );
    assert_eq!(
        slots.available_permits(),
        0,
        "config must not reopen media delivery slots"
    );
    assert!(!fixture.tasks.is_closed());
    assert!(
        !dropped.load(Ordering::SeqCst),
        "hot update must not shut down ongoing work"
    );
    drop((reservations, old_reservation, occupied_slot));
    fixture.cleanup().await;
    assert!(dropped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn rejected_schema_and_client_candidates_keep_the_previous_runtime_snapshot() {
    let mut fixture = Fixture::new();
    let previous = fixture.config();
    let old_limiter = fixture.plugin.limiter.clone();
    let old_download = fixture
        .plugin
        .state
        .lock()
        .unwrap()
        .downloads
        .as_ref()
        .unwrap()
        .clone();
    let reservation = old_download.try_reserve().unwrap();
    for failure in [json!({"concurrent_limit": 0}), json!({"proxy": "http://["})] {
        let mut updated = previous.clone();
        updated["enable_media_download"] = json!(true);
        updated["download_queue_limit"] = json!(3);
        for (key, value) in failure.as_object().unwrap() {
            updated[key] = value.clone();
        }
        assert!(fixture.plugin.on_config_changed(&updated).await.is_err());
        assert_eq!(fixture.config(), previous);
        assert!(Arc::ptr_eq(&fixture.plugin.limiter, &old_limiter));
        let state = fixture.plugin.state.lock().unwrap();
        assert!(state.renderer.is_none());
        assert!(state.downloads.as_ref().unwrap().try_reserve().is_none());
        assert!(Arc::ptr_eq(state.tasks.as_ref().unwrap(), &fixture.tasks));
        assert!(!fixture.tasks.is_closed());
    }
    drop(reservation);
    fixture.cleanup().await;
}

#[tokio::test]
async fn update_waits_for_account_mutations_and_preserves_the_latest_sessions() {
    let fixture = Fixture::new();
    let previous = fixture.config();
    let mut updated = previous.clone();
    updated["show_comments"] = json!(false);
    updated["video_duration_maximum"] = json!(120);
    let state = fixture.plugin.state.clone();
    let mutations = state.lock().unwrap().auth_mutations.clone();
    let mutation = mutations.lock().await;
    let (started, entered) = oneshot::channel();
    let Fixture {
        mut plugin,
        config_handle,
        tasks,
        directory,
    } = fixture;
    let callback = tokio::spawn(async move {
        let _ = started.send(());
        let result = plugin.on_config_changed(&updated).await;
        (plugin, result)
    });
    bounded(entered).await.unwrap();
    assert_eq!(
        serde_json::to_value(&state.lock().unwrap().config).unwrap(),
        previous
    );
    // Model an already-running login publishing while it owns the shared lock.
    // These are fixture strings, never persisted or sent to any service.
    let sessions = SessionCookies {
        bili: Some("SESSDATA=fixture-latest-bili; bili_jct=fixture-csrf".into()),
        ncm: Some("MUSIC_U=fixture-latest-ncm".into()),
        qqmusic: Some("qqmusic_key=fixture-latest-qq; qqmusic_uin=123".into()),
    };
    state.lock().unwrap().parser = Some(
        ParserManager::with_sessions(ResolverConfig::load(previous).unwrap(), sessions.clone())
            .unwrap(),
    );
    drop(mutation);
    let (plugin, result) = bounded(callback).await.unwrap();
    result.unwrap();
    let current = state
        .lock()
        .unwrap()
        .parser
        .as_ref()
        .unwrap()
        .session_cookies();
    assert_eq!(current.bili, sessions.bili);
    assert_eq!(current.ncm, sessions.ncm);
    assert_eq!(current.qqmusic, sessions.qqmusic);
    assert_eq!(state.lock().unwrap().config.video_duration_maximum, 120);
    assert!(!state.lock().unwrap().config.show_comments);
    Fixture {
        plugin,
        config_handle,
        tasks,
        directory,
    }
    .cleanup()
    .await;
}

#[tokio::test]
async fn disabling_live_stops_only_its_worker_and_keeps_other_tasks_available() {
    let mut fixture = Fixture::new();
    fixture.plugin.running = true;
    fixture.plugin.state.lock().unwrap().config.live_enabled = true;
    let poller = fixture.plugin.state.lock().unwrap().live_poller.clone();
    let fake_subs = crate::live::test_support::FakeSubscriptionsPort::new();
    let dropped = Arc::new(AtomicBool::new(false));
    let marker = DropSignal(dropped.clone());
    let (started, entered) = oneshot::channel();
    let mut first = Some((marker, started));
    poller
        .start_polling(
            &fixture.tasks,
            fake_subs.handle(),
            Duration::from_secs(60),
            move |_| {
                let first = first.take();
                async move {
                    let (_marker, started) = first.unwrap();
                    let _ = started.send(());
                    std::future::pending::<()>().await;
                }
            },
        )
        .await;
    bounded(entered).await.unwrap();
    let mut updated = fixture.config();
    updated["live_enabled"] = json!(false);
    bounded(fixture.plugin.on_config_changed(&updated))
        .await
        .unwrap();
    assert!(dropped.load(Ordering::SeqCst));
    assert!(!fixture.tasks.is_closed());
    let (done, finished) = oneshot::channel();
    assert!(fixture.tasks.try_spawn("still-available", async move {
        let _ = done.send(());
    }));
    bounded(finished).await.unwrap();
    fixture.cleanup().await;
}

#[tokio::test]
async fn preparing_configuration_updates_resources_without_starting_workers() {
    let mut fixture = Fixture::with_gate(BusinessGate::paused());
    let cleaner = fixture.plugin.state.lock().unwrap().cache_cleaner.clone();
    let mut config = fixture.config();
    config["live_enabled"] = json!(true);
    config["cache_cleanup_hours"] = json!(1);
    bounded(fixture.plugin.on_config_changed(&config))
        .await
        .unwrap();
    config["cache_cleanup_hours"] = json!(2);
    config["live_poll_interval"] = json!(120);
    bounded(fixture.plugin.on_config_changed(&config))
        .await
        .unwrap();
    assert_eq!(cleaner.settings().await, None);
    assert!(!fixture.plugin.running);
    assert_eq!(
        fixture
            .plugin
            .state
            .lock()
            .unwrap()
            .config
            .live_poll_interval,
        120
    );
    bounded(fixture.cleanup()).await;
}

#[tokio::test]
async fn enabled_workers_can_be_cancelled_before_the_host_releases_business() {
    use nuono_plugin::{
        api::waiter::WaitManager,
        core::{event_bus::EventBus, onebot_client::ApiClient},
    };
    let mut fixture = Fixture::with_gate(BusinessGate::paused());
    let fake_subs = crate::live::test_support::FakeSubscriptionsPort::new();
    {
        let mut state = fixture.plugin.state.lock().unwrap();
        state.config.live_enabled = true;
        state.subscriptions = fake_subs.handle();
        state.host_bot = Some(Arc::new(Bot::new(
            0,
            Arc::new(EventBus::new()),
            Arc::new(WaitManager::new()),
            Arc::new(ApiClient::new()),
            None,
            None,
        )));
    }
    bounded(fixture.plugin.on_enable()).await.unwrap();
    bounded(fixture.plugin.on_enable()).await.unwrap();
    assert!(fixture.plugin.running);
    bounded(fixture.plugin.on_disable()).await.unwrap();
    assert!(fixture.tasks.is_closed());
    assert!(!fixture.plugin.running);
    bounded(fixture.cleanup()).await;
}

#[tokio::test]
async fn scoped_event_configuration_overrides_global_defaults_per_event() {
    use nuono_plugin::config::{RuntimePluginConfiguration, with_runtime_configurations};
    use std::collections::HashMap;

    let fixture = Fixture::new();
    let mut group_config = fixture.config();
    group_config["blocked_keywords"] = json!(["group-secret"]);

    let scoped = HashMap::from([(
        "LinkShowNN".to_owned(),
        RuntimePluginConfiguration {
            values: Arc::new(group_config),
            enabled: true,
        },
    )]);
    let raw = json!({"post_type":"message","raw_message":"https://b23.tv/group-secret"});
    let event = Event::new(&raw);

    let response = with_runtime_configurations(scoped, fixture.plugin.on_message_listen(&event))
        .await
        .unwrap();
    assert!(matches!(response, PluginResponse::Stop));
    assert_eq!(fixture.plugin.state.lock().unwrap().metrics.blocked, 1);
    assert!(
        fixture
            .plugin
            .state
            .lock()
            .unwrap()
            .config
            .blocked_keywords
            .is_empty(),
        "单次事件局部覆盖不得污染全局站点配置"
    );

    // 另一会话禁用 B 站解析器时，不命中屏蔽统计且静默放行。
    let mut disabled_bili = fixture.config();
    disabled_bili["disabled_resolvers"] = json!(["bilibili"]);
    let scoped = HashMap::from([(
        "LinkShowNN".to_owned(),
        RuntimePluginConfiguration {
            values: Arc::new(disabled_bili),
            enabled: true,
        },
    )]);
    let response = with_runtime_configurations(scoped, fixture.plugin.on_message_listen(&event))
        .await
        .unwrap();
    assert!(matches!(response, PluginResponse::Continue));
    assert_eq!(fixture.plugin.state.lock().unwrap().metrics.blocked, 1);

    fixture.cleanup().await;
}
