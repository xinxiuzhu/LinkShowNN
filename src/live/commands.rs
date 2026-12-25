//! `url直播间` 命令：基于宿主统一订阅能力实现订阅、取消、列表与手动查询。

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use nuono_plugin::{
    CommandHandler, Subscription, SubscriptionQuery, SubscriptionRequest, SubscriptionTarget,
    SubscriptionTargetKind, Subscriptions, prelude::*,
};

use super::{LIVE_SUBSCRIPTION_TOPIC, same_session};
use crate::{resolver::ParserManager, runtime::state::RuntimeState};

struct LiveCommandHandler {
    state: Arc<Mutex<RuntimeState>>,
}

#[async_trait]
impl CommandHandler for LiveCommandHandler {
    async fn handle(&self, bot: &Bot, event: &Event<'_>, data: MatchData) -> Result<()> {
        let reply = handle(&self.state, event, &data.args).await?;
        bot.send(reply).await?;
        Ok(())
    }
}

pub(crate) fn commands(state: &Arc<Mutex<RuntimeState>>) -> Vec<Command> {
    vec![
        Command::new(
            "直播间",
            Arc::new(LiveCommandHandler {
                state: state.clone(),
            }),
        )
        .match_type(TriggerType::Prefix)
        .permission(PermissionLevel::GroupAdmin)
        .description("管理 B 站直播订阅与开播通知")
        .usage("直播间 sub|unsub|sublist|push [房间号]")
        .block(true),
    ]
}

// 插件前缀及命令名由宿主统一匹配，这里只处理匹配后的参数。
async fn handle(state: &Arc<Mutex<RuntimeState>>, event: &Event<'_>, args: &str) -> Result<String> {
    let (config, subscriptions, parser) = {
        let state = state
            .lock()
            .map_err(|_| anyhow::anyhow!("resolver state lock poisoned"))?;
        (
            state.config.clone(),
            state.subscriptions.clone(),
            state.parser.clone(),
        )
    };
    if !config.live_enabled {
        return Ok("直播订阅功能已禁用。".to_owned());
    }
    if !subscriptions.is_configured() {
        return Ok("直播订阅尚未初始化。".to_owned());
    }
    let target = SubscriptionTarget::from_event(event)?;
    let parts = args.split_whitespace().collect::<Vec<_>>();

    let reply = match parts.first().copied().unwrap_or("sublist") {
        "sub" => {
            subscribe(
                &subscriptions,
                event,
                &target,
                &parts,
                config.live_max_subscriptions,
            )
            .await?
        }
        "unsub" => unsubscribe(&subscriptions, event, &target, &parts).await?,
        "sublist" => list(&subscriptions, &target).await?,
        "push" => push(&subscriptions, &target, parser).await?,
        _ => "用法: <插件前缀>直播间 sub|unsub|sublist|push [房间号]".to_string(),
    };
    Ok(reply)
}

fn room_id(parts: &[&str], usage: &'static str) -> Result<u64> {
    parts
        .get(1)
        .context(usage)?
        .parse::<u64>()
        .context("直播间号无效")
}

async fn subscribe(
    subscriptions: &Subscriptions,
    event: &Event<'_>,
    target: &SubscriptionTarget,
    parts: &[&str],
    maximum: usize,
) -> Result<String> {
    let room = room_id(parts, "用法: <插件前缀>直播间 sub <房间号>")?;
    let room_str = room.to_string();
    let existing = subscriptions
        .list_all(SubscriptionQuery::for_topic(LIVE_SUBSCRIPTION_TOPIC))
        .await?;
    let already_exists = existing
        .iter()
        .any(|item| same_session(&item.target, target) && item.subject_key == room_str);
    if !already_exists && existing.len() >= maximum {
        return Ok("直播订阅已达到上限。".to_string());
    }

    let label = format!("B站直播间 {room}");
    let request = if target.kind == SubscriptionTargetKind::Private {
        SubscriptionRequest::personal(LIVE_SUBSCRIPTION_TOPIC, event)?
    } else {
        SubscriptionRequest::group(LIVE_SUBSCRIPTION_TOPIC, event)?
    }
    .subject(room_str, label);
    subscriptions.subscribe(request).await?;
    Ok(format!("已订阅 B站直播间 {room}"))
}

async fn unsubscribe(
    subscriptions: &Subscriptions,
    event: &Event<'_>,
    target: &SubscriptionTarget,
    parts: &[&str],
) -> Result<String> {
    let room = room_id(parts, "用法: <插件前缀>直播间 unsub <房间号>")?;
    let room_str = room.to_string();
    let removed = if target.kind == SubscriptionTargetKind::Private {
        subscriptions
            .unsubscribe_personal(LIVE_SUBSCRIPTION_TOPIC, &room_str, event)
            .await?
    } else {
        subscriptions
            .unsubscribe_group_subject(LIVE_SUBSCRIPTION_TOPIC, &room_str, event)
            .await?
    };
    Ok(if removed {
        format!("已取消订阅 B站直播间 {room}")
    } else {
        "未找到该直播间订阅。".to_string()
    })
}

/// 筛选属于当前会话的直播订阅，`sublist` 与 `push` 共用。
async fn owned(
    subscriptions: &Subscriptions,
    target: &SubscriptionTarget,
) -> Result<Vec<Subscription>> {
    let mut rows: Vec<Subscription> = subscriptions
        .list_all(SubscriptionQuery::for_topic(LIVE_SUBSCRIPTION_TOPIC))
        .await?
        .into_iter()
        .filter(|item| same_session(&item.target, target))
        .collect();
    rows.sort_by(|a, b| a.subject_key.cmp(&b.subject_key));
    Ok(rows)
}

async fn list(subscriptions: &Subscriptions, target: &SubscriptionTarget) -> Result<String> {
    let rooms = owned(subscriptions, target).await?;
    if rooms.is_empty() {
        return Ok("当前会话没有直播订阅。".to_string());
    }
    let lines = rooms
        .into_iter()
        .map(|item| {
            let room = item.subject_key.trim();
            let default_label = format!("B站直播间 {room}");
            let custom_label = item.subject_label.trim();
            let mut text = if !custom_label.is_empty()
                && custom_label != room
                && custom_label != default_label
            {
                format!("{room}（{custom_label}）")
            } else {
                room.to_owned()
            };
            if !item.enabled {
                text.push_str(" [已暂停]");
            }
            text
        })
        .collect::<Vec<_>>();
    Ok(format!("当前直播订阅:\n{}", lines.join("\n")))
}

async fn push(
    subscriptions: &Subscriptions,
    target: &SubscriptionTarget,
    parser: Option<ParserManager>,
) -> Result<String> {
    let Some(parser) = parser else {
        return Ok("解析器尚未初始化。".to_string());
    };
    let room_ids: BTreeSet<u64> = owned(subscriptions, target)
        .await?
        .into_iter()
        .filter_map(|item| item.subject_key.trim().parse::<u64>().ok())
        .collect();
    let mut lines = Vec::new();
    for room in room_ids {
        if let Ok(info) = parser.live_room(room).await {
            lines.push(format!(
                "{}: {} ({})",
                room,
                info.title,
                if info.live_status == 1 {
                    "直播中"
                } else {
                    "未开播"
                }
            ));
        }
    }
    Ok(if lines.is_empty() {
        "暂无可检查的直播订阅。".to_string()
    } else {
        lines.join("\n")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::test_support::FakeSubscriptionsPort;
    use nuono_plugin::domain::{
        BotIdentity, ConversationRef, DomainEvent, DomainEventKind, DomainMessage, IdentityKind,
        IdentityRef, IdentityScheme, Platform,
    };
    use serde_json::json;

    #[tokio::test]
    async fn registered_command_uses_local_name_and_matched_arguments() {
        let state = Arc::new(Mutex::new(RuntimeState::default()));
        let fake_subs = FakeSubscriptionsPort::new();
        {
            let mut state = state.lock().unwrap();
            state.config.live_enabled = true;
            state.subscriptions = fake_subs.handle();
        }
        let command = commands(&state).remove(0);
        assert_eq!(command.name, "直播间");
        assert_eq!(command.permission, PermissionLevel::GroupAdmin);
        assert_eq!(command.trigger_type, TriggerType::Prefix);
        assert!(command.block);
        assert!(command.handler.is_some());
        let raw = json!({
            "route":{"platform":"onebot","instance_id":"main","bot_self_id":"10001"},
            "message_type":"group","group_id":"12345",
            "raw_message":"自定义前缀直播间 sublist"
        });
        let event = Event::new(&raw);
        assert_eq!(
            handle(&state, &event, "sub 123").await.unwrap(),
            "已订阅 B站直播间 123"
        );
        let listed = handle(&state, &event, "sublist").await.unwrap();
        assert!(listed.contains("123"));
        assert!(!listed.contains("用法"));

        // 同一群换由另一 Bot 发起查看或退订，仍能命中同一条群订阅。
        let other_bot_raw = json!({
            "route":{"platform":"onebot","instance_id":"backup","bot_self_id":"10002"},
            "message_type":"group","group_id":"12345",
            "raw_message":"自定义前缀直播间 unsub 123"
        });
        let other_bot_event = Event::new(&other_bot_raw);
        assert_eq!(
            handle(&state, &other_bot_event, "unsub 123").await.unwrap(),
            "已取消订阅 B站直播间 123"
        );
        assert_eq!(
            handle(&state, &event, "sublist").await.unwrap(),
            "当前会话没有直播订阅。"
        );
    }

    #[tokio::test]
    async fn enforces_subscription_limit_while_allowing_resubscribe() {
        let state = Arc::new(Mutex::new(RuntimeState::default()));
        let fake_subs = FakeSubscriptionsPort::new();
        {
            let mut state = state.lock().unwrap();
            state.config.live_enabled = true;
            state.config.live_max_subscriptions = 1;
            state.subscriptions = fake_subs.handle();
        }
        let raw = json!({
            "route":{"platform":"onebot","instance_id":"main","bot_self_id":"10001"},
            "message_type":"group","group_id":"12345"
        });
        let event = Event::new(&raw);
        assert_eq!(
            handle(&state, &event, "sub 100").await.unwrap(),
            "已订阅 B站直播间 100"
        );
        // 达到上限后不允许新增不同房间。
        assert_eq!(
            handle(&state, &event, "sub 200").await.unwrap(),
            "直播订阅已达到上限。"
        );
        // 对已存在的同一房间重新订阅应幂等放行。
        assert_eq!(
            handle(&state, &event, "sub 100").await.unwrap(),
            "已订阅 B站直播间 100"
        );
    }

    #[tokio::test]
    async fn private_session_creates_and_removes_personal_subscription() {
        let state = Arc::new(Mutex::new(RuntimeState::default()));
        let fake_subs = FakeSubscriptionsPort::new();
        {
            let mut state = state.lock().unwrap();
            state.config.live_enabled = true;
            state.subscriptions = fake_subs.handle();
        }
        let actor = IdentityRef::new(
            Platform::OneBot,
            IdentityKind::User,
            IdentityScheme::Native,
            "90001",
            None::<String>,
        )
        .unwrap();
        let bot_id = IdentityRef::new(
            Platform::OneBot,
            IdentityKind::Bot,
            IdentityScheme::Native,
            "10001",
            None::<String>,
        )
        .unwrap();
        let bot_identity = BotIdentity::new("main", bot_id, None).unwrap();
        let now = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let raw = json!({
            "route":{"platform":"onebot","instance_id":"main","bot_self_id":"10001"},
            "message_type":"private","user_id":"90001"
        });
        let domain = DomainEvent::new(
            "evt-1",
            now,
            now,
            bot_identity,
            Some(actor.clone()),
            Some(ConversationRef::Direct {
                participant: actor.clone(),
                conversation: None,
            }),
            DomainEventKind::Message(
                DomainMessage::new("msg-1", Vec::new(), actor, raw.clone()).unwrap(),
            ),
            raw.clone(),
        )
        .unwrap();
        let event = Event::with_domain(&raw, Some(&domain));
        assert_eq!(
            handle(&state, &event, "sub 22637261").await.unwrap(),
            "已订阅 B站直播间 22637261"
        );
        let rows = fake_subs.snapshot();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].owner_user_id, Some(90001));
        assert_eq!(rows[0].subject_key, "22637261");

        assert_eq!(
            handle(&state, &event, "unsub 22637261").await.unwrap(),
            "已取消订阅 B站直播间 22637261"
        );
        assert!(fake_subs.snapshot().is_empty());
    }

    #[test]
    fn channel_session_retains_parent_for_later_delivery() {
        let event = json!({
            "route": {"platform": "discord", "instance_id": "main", "bot_self_id": "bot"},
            "message_type": "channel",
            "channel_id": "18446744073709551615",
            "guild_id": "guild"
        });
        let target = SubscriptionTarget::from_event(&Event::new(&event)).unwrap();
        assert_eq!(target.kind, SubscriptionTargetKind::Channel);
        assert_eq!(target.platform, "discord");
        assert_eq!(target.native_target_id, "18446744073709551615");
        assert_eq!(target.native_parent_id, "guild");
    }
}
