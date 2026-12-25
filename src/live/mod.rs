//! B 站直播订阅：基于宿主统一订阅能力管理命令、投递与开播轮询。

mod commands;
mod polling;

use nuono_plugin::SubscriptionTarget;

/// B 站直播开播提醒订阅主题标识。
pub(crate) const LIVE_SUBSCRIPTION_TOPIC: &str = "bilibili-live";

pub(crate) use commands::commands;
pub use polling::{LivePoller, start_polling};

/// 判断两条订阅目标是否指向同一个聊天会话（忽略具体首选 Bot 实例，便于跨 Bot 路由无缝接管）。
pub(crate) fn same_session(a: &SubscriptionTarget, b: &SubscriptionTarget) -> bool {
    a.kind == b.kind
        && a.platform == b.platform
        && a.namespace == b.namespace
        && a.native_parent_id == b.native_parent_id
        && a.native_target_id == b.native_target_id
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::{Arc, Mutex};

    use nuono_plugin::{
        CursorMatch, DeliveryFailureOutcome, DeliveryFailurePolicy, NuonoResult,
        PluginSubscriptionsPort, RuntimeBotRoute, Subscription, SubscriptionQuery,
        SubscriptionRequest, SubscriptionScope, SubscriptionTarget, Subscriptions, async_trait,
        domain::{ConversationRef, IdentityRef},
    };

    use super::same_session;

    /// 供单元测试使用的轻量内存订阅桩，完整模拟宿主增删、游标确认与失败熔断语义。
    #[derive(Default)]
    pub(crate) struct FakeSubscriptionsPort {
        next_id: Mutex<i64>,
        rows: Mutex<Vec<Subscription>>,
    }

    impl FakeSubscriptionsPort {
        pub(crate) fn new() -> Arc<Self> {
            Arc::new(Self {
                next_id: Mutex::new(1),
                rows: Mutex::new(Vec::new()),
            })
        }

        pub(crate) fn handle(self: &Arc<Self>) -> Subscriptions {
            Subscriptions::from_port(self.clone())
        }

        pub(crate) fn snapshot(&self) -> Vec<Subscription> {
            self.rows.lock().unwrap().clone()
        }
    }

    fn resolve_target(target: &SubscriptionTarget) -> Option<nuono_plugin::RuntimeMessageTarget> {
        let instance_id = target.preferred_instance_id.as_deref().unwrap_or("default");
        let bot_id = target.preferred_bot_id.as_deref().unwrap_or("10000");
        Some(target.to_runtime_target(RuntimeBotRoute::new(&target.platform, instance_id, bot_id)))
    }

    #[async_trait]
    impl PluginSubscriptionsPort for FakeSubscriptionsPort {
        async fn subscribe(&self, request: SubscriptionRequest) -> NuonoResult<Subscription> {
            let owner_user_id = request.owner_user_id.or_else(|| {
                request
                    .owner_identity
                    .as_ref()
                    .and_then(|id| id.value().as_str().parse::<i64>().ok())
                    .or_else(|| request.owner_identity.as_ref().map(|_| 1))
            });
            let resolved = resolve_target(&request.target);
            let mut rows = self.rows.lock().unwrap();
            if let Some(existing) = rows.iter_mut().find(|item| {
                item.topic == request.topic
                    && item.subject_key == request.subject_key
                    && item.owner_user_id == owner_user_id
                    && same_session(&item.target, &request.target)
            }) {
                existing.subject_label = request.subject_label;
                existing.target = request.target;
                existing.resolved_target = resolved;
                existing.enabled = true;
                existing.pause_reason = None;
                existing.consecutive_failures = 0;
                existing.last_error = None;
                existing.data = request.data;
                existing.revision += 1;
                return Ok(existing.clone());
            }
            let mut next_id = self.next_id.lock().unwrap();
            let id = *next_id;
            *next_id += 1;
            let created = Subscription::from_parts(
                id,
                request.topic,
                request.subject_key,
                request.subject_label,
                owner_user_id.is_none().then_some(id),
                owner_user_id,
                request.target,
                resolved,
                true,
                None,
                request.data,
                1,
                None,
                None,
                0,
                None,
                1_700_000_000_000,
                1_700_000_000_000,
            );
            rows.push(created.clone());
            Ok(created)
        }

        async fn unsubscribe_group(
            &self,
            topic: &str,
            subject_key: &str,
            target: &SubscriptionTarget,
            _conversation: Option<&ConversationRef>,
        ) -> NuonoResult<bool> {
            let mut rows = self.rows.lock().unwrap();
            let before = rows.len();
            rows.retain(|item| {
                !(item.owner_user_id.is_none()
                    && item.topic == topic
                    && item.subject_key == subject_key
                    && same_session(&item.target, target))
            });
            Ok(rows.len() != before)
        }

        async fn unsubscribe_user(
            &self,
            topic: &str,
            subject_key: &str,
            owner_user_id: Option<i64>,
            owner_identity: Option<&IdentityRef>,
            target: &SubscriptionTarget,
        ) -> NuonoResult<bool> {
            let resolved_owner = owner_user_id.or_else(|| {
                owner_identity
                    .and_then(|id| id.value().as_str().parse::<i64>().ok())
                    .or_else(|| owner_identity.map(|_| 1))
            });
            let mut rows = self.rows.lock().unwrap();
            let before = rows.len();
            rows.retain(|item| {
                !(item.owner_user_id == resolved_owner
                    && item.topic == topic
                    && item.subject_key == subject_key
                    && same_session(&item.target, target))
            });
            Ok(rows.len() != before)
        }

        async fn remove_by_id(&self, id: i64) -> NuonoResult<bool> {
            let mut rows = self.rows.lock().unwrap();
            let before = rows.len();
            rows.retain(|item| item.id != id);
            Ok(rows.len() != before)
        }

        async fn remove_by_subject(
            &self,
            topic: Option<&str>,
            subject_key: &str,
            owner_user_id: Option<i64>,
        ) -> NuonoResult<u64> {
            let mut rows = self.rows.lock().unwrap();
            let before = rows.len();
            rows.retain(|item| {
                let topic_match = topic.is_none_or(|t| item.topic == t);
                let owner_match = owner_user_id.is_none_or(|u| item.owner_user_id == Some(u));
                !(topic_match && owner_match && item.subject_key == subject_key)
            });
            Ok((before - rows.len()) as u64)
        }

        async fn deliverable(&self, query: SubscriptionQuery) -> NuonoResult<Vec<Subscription>> {
            let all = self.list_all(query).await?;
            Ok(all
                .into_iter()
                .filter(|item| item.enabled && item.resolved_target.is_some())
                .collect())
        }

        async fn list_all(&self, query: SubscriptionQuery) -> NuonoResult<Vec<Subscription>> {
            let rows = self.rows.lock().unwrap();
            Ok(rows
                .iter()
                .filter(|item| query.topic.as_deref().is_none_or(|t| item.topic == t))
                .filter(|item| {
                    query
                        .subject_key
                        .as_deref()
                        .is_none_or(|k| item.subject_key == k)
                })
                .filter(|item| match query.scope {
                    Some(SubscriptionScope::Group) => item.owner_user_id.is_none(),
                    Some(SubscriptionScope::User) => item.owner_user_id.is_some(),
                    _ => true,
                })
                .filter(|item| query.group_id.is_none_or(|gid| item.group_id == Some(gid)))
                .filter(|item| {
                    query
                        .owner_user_id
                        .is_none_or(|uid| item.owner_user_id == Some(uid))
                })
                .filter(|item| query.after_id.is_none_or(|after| item.id > after))
                .cloned()
                .collect())
        }

        async fn pause(
            &self,
            id: i64,
            reason: Option<String>,
        ) -> NuonoResult<Option<Subscription>> {
            let mut rows = self.rows.lock().unwrap();
            let Some(item) = rows.iter_mut().find(|item| item.id == id) else {
                return Ok(None);
            };
            item.enabled = false;
            item.pause_reason = reason;
            item.revision += 1;
            Ok(Some(item.clone()))
        }

        async fn resume(&self, id: i64) -> NuonoResult<Option<Subscription>> {
            let mut rows = self.rows.lock().unwrap();
            let Some(item) = rows.iter_mut().find(|item| item.id == id) else {
                return Ok(None);
            };
            item.enabled = true;
            item.pause_reason = None;
            item.consecutive_failures = 0;
            item.last_error = None;
            item.revision += 1;
            Ok(Some(item.clone()))
        }

        async fn mark_delivered(
            &self,
            id: i64,
            expected_revision: i64,
            expected_cursor: CursorMatch,
            next_cursor: Option<String>,
        ) -> NuonoResult<bool> {
            let mut rows = self.rows.lock().unwrap();
            let Some(item) = rows.iter_mut().find(|item| item.id == id) else {
                return Ok(false);
            };
            if item.revision != expected_revision {
                return Ok(false);
            }
            let cursor_ok = match &expected_cursor {
                CursorMatch::Any => true,
                CursorMatch::Unset => item.delivery_cursor.is_none(),
                CursorMatch::Exact(value) => item.delivery_cursor.as_deref() == Some(value),
                _ => true,
            };
            if !cursor_ok {
                return Ok(false);
            }
            item.delivery_cursor = next_cursor;
            item.last_delivered_at_ms = Some(1_700_000_001_000);
            item.consecutive_failures = 0;
            item.last_error = None;
            item.revision += 1;
            Ok(true)
        }

        async fn mark_failed(
            &self,
            id: i64,
            expected_revision: i64,
            error_message: String,
            policy: DeliveryFailurePolicy,
        ) -> NuonoResult<DeliveryFailureOutcome> {
            let mut rows = self.rows.lock().unwrap();
            let Some(item) = rows.iter_mut().find(|item| item.id == id) else {
                return Ok(DeliveryFailureOutcome::new(false, 0, false));
            };
            if item.revision != expected_revision {
                return Ok(DeliveryFailureOutcome::new(
                    false,
                    item.consecutive_failures,
                    false,
                ));
            }
            item.consecutive_failures += 1;
            item.last_error = Some(error_message);
            let auto_paused = policy
                .auto_pause_after
                .is_some_and(|limit| item.consecutive_failures >= i64::from(limit));
            if auto_paused {
                item.enabled = false;
                item.pause_reason = policy.pause_reason;
            }
            item.revision += 1;
            Ok(DeliveryFailureOutcome::new(
                true,
                item.consecutive_failures,
                auto_paused,
            ))
        }
    }
}
