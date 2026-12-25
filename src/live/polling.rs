//! 宿主任务生命周期与 B 站开播轮询。
//!
//! 仅在「确认未开播 → 开播」时推送；首次检查只记基线，发送失败保留旧状态重试，
//! 并向宿主汇报投递成功或连续失败状态以支持控制台观测和自动熔断。

use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Result;
use nuono_plugin::{
    CursorMatch, DeliveryFailurePolicy, PluginTaskScope, Subscription, Subscriptions,
};
use tokio::sync::oneshot;
use tracing::warn;

use super::LIVE_SUBSCRIPTION_TOPIC;
use crate::{resolver::bilibili::LiveInfo, runtime::state::RuntimeState};

struct PollTask {
    cancel: oneshot::Sender<()>,
    finished: oneshot::Receiver<()>,
}

#[derive(Clone, Default)]
pub struct LivePoller {
    task: Arc<Mutex<Option<PollTask>>>,
}

impl LivePoller {
    pub async fn start_polling<F, Fut>(
        &self,
        tasks: &PluginTaskScope,
        subscriptions: Subscriptions,
        interval: Duration,
        mut poll: F,
    ) where
        F: FnMut(Vec<Subscription>) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.stop().await;
        let (cancel, cancelled) = oneshot::channel();
        let (done, finished) = oneshot::channel();
        tasks.spawn("bilibili-live-poll", async move {
            let polling = async move {
                let mut ticker = tokio::time::interval(interval.max(Duration::from_secs(60)));
                loop {
                    ticker.tick().await;
                    match subscriptions.deliverable(LIVE_SUBSCRIPTION_TOPIC).await {
                        Ok(list) => poll(list).await,
                        Err(err) => {
                            warn!(error = %err, "查询可投递 B 站直播订阅失败");
                        }
                    }
                }
            };
            tokio::select! { _ = cancelled => {}, _ = polling => {} }
            let _ = done.send(());
        });
        if let Ok(mut slot) = self.task.lock() {
            *slot = Some(PollTask { cancel, finished });
        }
    }

    pub async fn stop(&self) {
        let handle = self.task.lock().ok().and_then(|mut slot| slot.take());
        if let Some(handle) = handle {
            let _ = handle.cancel.send(());
            let _ = handle.finished.await;
        }
    }
}

/// 启动轮询；功能关闭或依赖未就绪时静默返回，由插件生命周期决定是否重试。
pub async fn start_polling(state: &Arc<Mutex<RuntimeState>>) -> Result<()> {
    let (config, subscriptions, poller, parser, bot, tasks) = {
        let guard = state
            .lock()
            .map_err(|_| anyhow::anyhow!("resolver state lock poisoned"))?;
        (
            guard.config.clone(),
            guard.subscriptions.clone(),
            guard.live_poller.clone(),
            guard.parser.clone(),
            guard.host_bot.clone(),
            guard.tasks.clone(),
        )
    };
    if !config.live_enabled || !subscriptions.is_configured() {
        return Ok(());
    }
    let (Some(parser), Some(bot), Some(tasks)) = (parser, bot, tasks) else {
        return Ok(());
    };
    let previous = Arc::new(Mutex::new(HashMap::<i64, bool>::new()));
    let subs_for_poll = subscriptions.clone();
    poller
        .start_polling(
            &tasks,
            subscriptions,
            Duration::from_secs(config.live_poll_interval.max(60)),
            move |deliverable| {
                let parser = parser.clone();
                let bot = bot.clone();
                let subs_for_poll = subs_for_poll.clone();
                let previous = previous.clone();
                async move {
                    poll_once(
                        deliverable,
                        &subs_for_poll,
                        &previous,
                        move |room_id| {
                            let parser = parser.clone();
                            async move { parser.live_room(room_id).await }
                        },
                        move |sub: Subscription, notice: String| {
                            let bot = bot.clone();
                            async move { sub.send_notify(&bot, notice).await.map_err(Into::into) }
                        },
                    )
                    .await;
                }
            },
        )
        .await;
    Ok(())
}

/// 单轮直播轮询：按房间号去重请求 B 站接口，再逐条投递并同步更新宿主订阅状态。
async fn poll_once<Fetch, FetchFut, SendFn, SendFut>(
    deliverable: Vec<Subscription>,
    subscriptions: &Subscriptions,
    previous: &Mutex<HashMap<i64, bool>>,
    mut fetch_room: Fetch,
    mut send_notice: SendFn,
) where
    Fetch: FnMut(u64) -> FetchFut,
    FetchFut: Future<Output = Result<LiveInfo>>,
    SendFn: FnMut(Subscription, String) -> SendFut,
    SendFut: Future<Output = Result<()>>,
{
    let mut by_room: BTreeMap<u64, Vec<Subscription>> = BTreeMap::new();
    for sub in deliverable {
        let Ok(room_id) = sub.subject_key.trim().parse::<u64>() else {
            // 后台手动录入了非数字房间号时立即自动暂停，避免轮询空转。
            let _ = subscriptions
                .mark_failed(
                    sub.id,
                    sub.revision,
                    "无效的 B 站直播间号",
                    DeliveryFailurePolicy::pause_immediately("无效的 B 站直播间号"),
                )
                .await;
            continue;
        };
        by_room.entry(room_id).or_default().push(sub);
    }

    for (room_id, watchers) in by_room {
        let Ok(info) = fetch_room(room_id).await else {
            continue;
        };
        let live_now = info.live_status == 1;
        for sub in watchers {
            let sub_id = sub.id;
            let sub_revision = sub.revision;
            let seen = previous
                .lock()
                .ok()
                .and_then(|values| values.get(&sub_id).copied());
            if !should_notify(seen, live_now) {
                if let Ok(mut values) = previous.lock() {
                    values.insert(sub_id, live_now);
                }
                continue;
            }
            let notice = format!("B站直播提醒\n{}\n房间: {room_id}", info.title);
            match send_notice(sub, notice).await {
                Ok(()) => {
                    if let Ok(mut values) = previous.lock() {
                        values.insert(sub_id, true);
                    }
                    let _ = subscriptions
                        .mark_delivered(sub_id, sub_revision, CursorMatch::Any, None)
                        .await;
                }
                Err(err) => {
                    let _ = subscriptions
                        .mark_failed(
                            sub_id,
                            sub_revision,
                            &err.to_string(),
                            DeliveryFailurePolicy::default_circuit_breaker(),
                        )
                        .await;
                }
            }
        }
    }
}

fn should_notify(seen: Option<bool>, live_now: bool) -> bool {
    seen == Some(false) && live_now
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use nuono_plugin::{SubscriptionRequest, SubscriptionTarget};

    use super::*;
    use crate::live::test_support::FakeSubscriptionsPort;

    fn sample_live_info(room_id: u64, live_status: i32) -> LiveInfo {
        LiveInfo {
            room_id,
            title: "测试直播标题".into(),
            cover_url: None,
            live_status,
            online: None,
            area: None,
            parent_area: None,
            anchor: None,
            anchor_mid: None,
            avatar_url: None,
        }
    }

    #[tokio::test]
    async fn host_scope_cancels_polling_and_allows_restart() {
        let fake_subs = FakeSubscriptionsPort::new();
        let poller = LivePoller::default();
        let tasks = PluginTaskScope::new("linkshownn-test");
        let (started, ready) = oneshot::channel();
        let mut started = Some(started);
        poller
            .start_polling(
                &tasks,
                fake_subs.handle(),
                Duration::from_secs(60),
                move |_| {
                    let started = started.take();
                    async move {
                        if let Some(started) = started {
                            let _ = started.send(());
                        }
                        std::future::pending::<()>().await;
                    }
                },
            )
            .await;
        tokio::time::timeout(Duration::from_secs(2), ready)
            .await
            .unwrap()
            .unwrap();
        tasks.shutdown().await;
        tokio::time::timeout(Duration::from_secs(2), poller.stop())
            .await
            .unwrap();
        poller
            .start_polling(
                &tasks,
                fake_subs.handle(),
                Duration::from_secs(60),
                |_| async {},
            )
            .await;
        tokio::time::timeout(Duration::from_secs(2), poller.stop())
            .await
            .unwrap();
        tasks.shutdown().await;
    }

    #[test]
    fn notifies_only_on_offline_to_live_transition() {
        assert!(should_notify(Some(false), true));
        assert!(!should_notify(None, true));
        assert!(!should_notify(Some(true), true));
        assert!(!should_notify(Some(true), false));
        assert!(!should_notify(Some(false), false));
    }

    #[tokio::test]
    async fn deduplicates_room_queries_and_updates_delivery_status() {
        let fake_subs = FakeSubscriptionsPort::new();
        let subs = fake_subs.handle();
        for group_id in ["100", "200"] {
            let req = SubscriptionRequest::for_group(
                LIVE_SUBSCRIPTION_TOPIC,
                SubscriptionTarget::group("onebot", "", group_id),
            )
            .unwrap()
            .subject("21452505", "测试主播");
            subs.subscribe(req).await.unwrap();
        }
        let previous = Mutex::new(HashMap::new());
        let fetches = Arc::new(AtomicUsize::new(0));
        let sent = Arc::new(Mutex::new(Vec::<String>::new()));

        // 第一轮未开播：只记录基线，不发送通知，且两个群共用一次房间接口请求。
        let deliverable = subs.deliverable(LIVE_SUBSCRIPTION_TOPIC).await.unwrap();
        poll_once(
            deliverable,
            &subs,
            &previous,
            {
                let fetches = fetches.clone();
                move |room| {
                    fetches.fetch_add(1, Ordering::SeqCst);
                    async move { Ok(sample_live_info(room, 0)) }
                }
            },
            {
                let sent = sent.clone();
                move |sub, notice| {
                    sent.lock()
                        .unwrap()
                        .push(format!("{}:{notice}", sub.target.native_target_id));
                    async { Ok(()) }
                }
            },
        )
        .await;
        assert_eq!(fetches.load(Ordering::SeqCst), 1);
        assert!(sent.lock().unwrap().is_empty());

        // 第二轮开播：仍只查一次接口，向两个群推送并记录投递时间。
        let deliverable = subs.deliverable(LIVE_SUBSCRIPTION_TOPIC).await.unwrap();
        poll_once(
            deliverable,
            &subs,
            &previous,
            {
                let fetches = fetches.clone();
                move |room| {
                    fetches.fetch_add(1, Ordering::SeqCst);
                    async move { Ok(sample_live_info(room, 1)) }
                }
            },
            {
                let sent = sent.clone();
                move |sub, notice| {
                    sent.lock()
                        .unwrap()
                        .push(format!("{}:{notice}", sub.target.native_target_id));
                    async { Ok(()) }
                }
            },
        )
        .await;
        assert_eq!(fetches.load(Ordering::SeqCst), 2);
        assert_eq!(sent.lock().unwrap().len(), 2);
        for row in fake_subs.snapshot() {
            assert!(row.last_delivered_at_ms.is_some());
            assert_eq!(row.consecutive_failures, 0);
        }
    }

    #[tokio::test]
    async fn invalid_subject_key_pauses_immediately_and_delivery_errors_trip_circuit_breaker() {
        let fake_subs = FakeSubscriptionsPort::new();
        let subs = fake_subs.handle();

        // 非法房间号应在首次轮询时立刻自动暂停。
        let invalid_req = SubscriptionRequest::for_group(
            LIVE_SUBSCRIPTION_TOPIC,
            SubscriptionTarget::group("onebot", "", "999"),
        )
        .unwrap()
        .subject("not-a-room", "错填房间号");
        let invalid_sub = subs.subscribe(invalid_req).await.unwrap();

        let valid_req = SubscriptionRequest::for_group(
            LIVE_SUBSCRIPTION_TOPIC,
            SubscriptionTarget::group("onebot", "", "888"),
        )
        .unwrap()
        .subject("12345", "正常房间");
        let valid_sub = subs.subscribe(valid_req).await.unwrap();

        let previous = Mutex::new(HashMap::from([(valid_sub.id, false)]));
        for _ in 0..3 {
            let deliverable = subs.deliverable(LIVE_SUBSCRIPTION_TOPIC).await.unwrap();
            poll_once(
                deliverable,
                &subs,
                &previous,
                |room| async move { Ok(sample_live_info(room, 1)) },
                |_sub, _notice| async { Err(anyhow::anyhow!("bot disconnected")) },
            )
            .await;
        }

        let snapshot = fake_subs.snapshot();
        let invalid_after = snapshot.iter().find(|s| s.id == invalid_sub.id).unwrap();
        assert!(!invalid_after.enabled);
        assert_eq!(
            invalid_after.pause_reason.as_deref(),
            Some("无效的 B 站直播间号")
        );

        let valid_after = snapshot.iter().find(|s| s.id == valid_sub.id).unwrap();
        assert!(!valid_after.enabled);
        assert_eq!(valid_after.consecutive_failures, 3);
        assert_eq!(valid_after.last_error.as_deref(), Some("bot disconnected"));
    }
}
