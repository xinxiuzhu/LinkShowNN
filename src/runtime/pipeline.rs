//! 消息 -> 解析 -> 回复 的主流程。
//!
//! 顺序是有意的：先做不花钱的判断（平台开关、黑名单、原文关键词、冷却），
//! 拿到并发许可后才发网络请求。关键词查两次——解析前查原文，解析后查卡片文本，
//! 因为标题里的词在解析完成前是看不到的。

use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, Result};
use nuono_plugin::{SendableMessage, prelude::*};
use serde_json::Value;
use tokio::sync::Semaphore;
use tracing::warn;

use super::{gate, state, state::RuntimeState};
use crate::{
    config::ResolverConfig, resolver::ParserManager, resolver::Platform,
    resolver::url_policy as url_guard,
};
use crate::{delivery, download::task as download_task};

/// 处理一条消息。返回 `Continue` 表示本插件不接这条消息。
pub async fn run(
    state: &Arc<Mutex<RuntimeState>>,
    limiter: &Semaphore,
    event: &Event<'_>,
    config: &ResolverConfig,
    parser: &ParserManager,
) -> Result<PluginResponse> {
    // 小程序卡片的正文在 JSON 里，不在 text 字段。
    let card_url = config
        .enable_parse_miniapp
        .then(|| extract_card_url(event.raw()))
        .flatten();
    let direct_text = card_url.as_deref().unwrap_or_else(|| event.command_text());
    let (text, matched) = if let Some(matched) = parser.match_url(direct_text) {
        (direct_text.to_owned(), matched)
    } else if !event.command_prefix().is_empty()
        && let Some(quoted_text) = event.reply_snapshot().and_then(|snapshot| snapshot.text)
        && let Some(matched) = parser.match_url(&quoted_text)
    {
        // 仅在显式前缀触发（例如回复含链接消息并发送 `url`）时读取宿主补齐的引用快照，
        // 自动监听不回溯旧引用，避免普通回复触发重复解析。
        (quoted_text, matched)
    } else {
        return Ok(PluginResponse::Continue);
    };
    if matched.platform == Platform::Twitter && !config.twitter_enabled {
        return Ok(PluginResponse::Continue);
    }

    let user = event
        .user_id_str()
        .unwrap_or_else(|| event.user_id().to_string());
    let group = event.group_id_str();
    if let Some(rejection) = gate::check(config, matched.platform, &user, group.as_deref(), &text) {
        return reject(state, rejection);
    }

    let key = format!("{}:{}", group.as_deref().unwrap_or("private"), user);
    let cooldown = state::with(state, |state| {
        let rejection = gate::take_cooldown(
            &mut state.last_calls,
            &key,
            config.user_cooldown,
            Instant::now(),
        );
        if rejection.is_none() {
            state.metrics.attempt();
        }
        rejection
    })?;
    if let Some(gate::Rejection::Cooldown { remaining }) = cooldown {
        return delivery::reply_message(
            event,
            format!("解析请求过于频繁，请 {remaining} 秒后再试。").into(),
        );
    }

    let _permit = limiter
        .acquire()
        .await
        .context("resolver concurrency semaphore closed")?;

    let resolved = match parser.resolve_with_config(&matched, config).await {
        Ok(resolved) => resolved,
        Err(error) => {
            state::with(state, |state| state.metrics.failure())?;
            // URL 可能带 token 等敏感 query，落日志前先脱敏。
            warn!(
                platform = matched.platform.as_str(),
                url = %url_guard::redact(&matched.url),
                error = %error,
                "URL resolver failed"
            );
            return delivery::reply_message(
                event,
                resolver_failure_message(matched.platform, &error).into(),
            );
        }
    };

    // 解析后再查一次关键词：命中的可能是标题或简介里的词。
    if gate::blocks_keyword(config, &resolved.filter_text()) {
        return reject(state, gate::Rejection::BlockedKeyword);
    }
    state::with(state, |state| state.metrics.success())?;

    let first = config
        .enable_media_download
        .then(|| download_task::schedule(state, event, &resolved, config.video_duration_maximum))
        .flatten();
    let card = resolved.card();
    if card.is_gallery() {
        let host = state::with(state, |state| {
            state.host_bot.clone().zip(state.tasks.clone())
        })?;
        let Some((bot, tasks)) = host else {
            // No host route is available: retain useful text without handing
            // credential-sensitive picture URLs to an unrelated client.
            return finish(
                event,
                delivery::gallery_unavailable_text(&card).into(),
                first,
            )
            .await;
        };
        let target = delivery::ReplyTarget::new(bot, event)?;
        let gallery =
            crate::download::gallery::prepare(card.clone(), &config.proxy, tasks.clone()).await;
        if tasks.is_closed() {
            return Ok(PluginResponse::Continue);
        }
        let sent = match gallery {
            Ok(gallery) => match first {
                Some(first) => first.send_gallery(gallery).await,
                None => {
                    delivery::send_scoped(target, tasks, delivery::PreparedReply::Gallery(gallery))
                        .await
                }
            },
            Err(error) => {
                warn!(platform = matched.platform.as_str(), error = %error, "图集原图获取失败");
                // Do not release a video when the gallery could not be prepared.
                drop(first);
                let text = delivery::gallery_unavailable_text(&card);
                delivery::send_scoped(target, tasks, delivery::PreparedReply::Message(text.into()))
                    .await
            }
        };
        if let Err(error) = sent {
            warn!(platform = matched.platform.as_str(), error = %error, "图集发送未确认，取消后续媒体发送");
        }
        return Ok(PluginResponse::Stop);
    }
    let renderer = if config.render_cards {
        state::with(state, |state| state.renderer.clone())?
    } else {
        None
    };
    if let Some(renderer) = renderer {
        let response = async {
            let bytes = renderer.render(card.clone()).await?;
            delivery::image_message(bytes).await
        }
        .await;
        if renderer.is_closed() {
            return Ok(PluginResponse::Continue);
        }
        match response {
            Ok(message) => return finish(event, message, first).await,
            Err(error) => warn!(platform = matched.platform.as_str(), error = %error,
                "图文卡片生成失败，回退原图文消息"),
        }
    }
    // 回退消息里的图片由插件下载后内嵌；远程 URL 交给 OneBot 后端会整条发送失败。
    let message = delivery::fallback_card_message(&card, &config.proxy).await;
    finish(event, message, first).await
}

fn resolver_failure_message(platform: Platform, error: &anyhow::Error) -> &'static str {
    if let Some(request_error) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<reqwest::Error>())
    {
        if request_error.is_timeout() {
            return "解析请求超时，请检查插件代理和网络连接后重试。";
        }
        if request_error.is_connect() {
            return "解析请求连接失败，请检查插件的代理地址、端口及网络连接。";
        }
    }
    match platform {
        Platform::Xiaohongshu if error.is::<crate::resolver::xiaohongshu::PageAccessError>() => {
            "小红书返回了不可访问或验证页面，暂时无法读取这篇笔记。"
        }
        Platform::Douyin => {
            "此抖音链接暂时无法解析：未读取到可用的公开作品内容，可能存在平台验证或页面兼容限制。"
        }
        _ => "未能从此链接解析到可用内容。",
    }
}

async fn finish(
    event: &Event<'_>,
    message: SendableMessage,
    first: Option<download_task::CardFirst>,
) -> Result<PluginResponse> {
    if let Some(first) = first {
        if let Err(error) = first.send(message).await {
            warn!(error = %error, "解析卡片未确认发送，取消后续媒体发送");
        }
        // Already sent directly (or outcome unknown); never send it twice.
        Ok(PluginResponse::Stop)
    } else {
        delivery::reply_message(event, message)
    }
}

/// 关键词命中要计入屏蔽统计并截断事件链；其余拒绝静默放行给后续插件。
fn reject(state: &Mutex<RuntimeState>, rejection: gate::Rejection) -> Result<PluginResponse> {
    if rejection != gate::Rejection::BlockedKeyword {
        return Ok(PluginResponse::Continue);
    }
    state::with(state, |state| state.metrics.block())?;
    Ok(PluginResponse::Stop)
}

/// 从小程序/分享卡片的 json 段里取原始链接。
///
/// 先认已知字段名，再退回逐层搜索；`data` 常是一层被转义的 JSON 字符串，
/// 所以字符串分支要再解析一次。URL 取出后还原 HTML 实体，否则 query 会断。
pub fn extract_card_url(event: &Value) -> Option<String> {
    fn find_url(value: &Value) -> Option<String> {
        match value {
            Value::Object(map) => {
                for key in ["qqdocurl", "jumpUrl", "jump_url", "url", "link"] {
                    if let Some(url) = map.get(key).and_then(Value::as_str)
                        && (url.starts_with("http://") || url.starts_with("https://"))
                    {
                        return Some(url.replace("&amp;", "&").replace("&#44;", ","));
                    }
                }
                map.values().find_map(find_url)
            }
            Value::Array(values) => values.iter().find_map(find_url),
            Value::String(raw) => serde_json::from_str::<Value>(raw)
                .ok()
                .and_then(|value| find_url(&value)),
            _ => None,
        }
    }

    event
        .get("message")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|segment| segment.get("type").and_then(Value::as_str) == Some("json"))
        .find_map(|segment| segment.get("data").and_then(find_url))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn connection_failure_reports_proxy_settings_for_every_platform() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let error = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://{address}/?token=fixture-secret"))
            .send()
            .await
            .unwrap_err()
            .without_url();
        assert!(error.is_connect(), "expected a refused connection: {error}");
        let error = anyhow::Error::new(error).context("platform request failed");
        for &platform in Platform::all() {
            assert_eq!(
                resolver_failure_message(platform, &error),
                "解析请求连接失败，请检查插件的代理地址、端口及网络连接。",
                "platform: {platform:?}"
            );
        }
    }

    #[tokio::test]
    async fn request_timeout_reports_network_failure() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let error = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_millis(50))
            .build()
            .unwrap()
            .get(format!("http://{}/", listener.local_addr().unwrap()))
            .send()
            .await
            .unwrap_err()
            .without_url();
        assert!(error.is_timeout(), "expected a timed out request: {error}");
        let error = anyhow::Error::new(error).context("platform request failed");
        assert_eq!(
            resolver_failure_message(Platform::Twitter, &error),
            "解析请求超时，请检查插件代理和网络连接后重试。"
        );
    }

    #[test]
    fn platform_access_failure_is_distinct_from_incomplete_content() {
        let blocked = anyhow::Error::new(crate::resolver::xiaohongshu::PageAccessError::Platform(
            300031,
        ))
        .context("小红书公开分享页未返回可用笔记内容");
        assert_eq!(
            resolver_failure_message(Platform::Xiaohongshu, &blocked),
            "小红书返回了不可访问或验证页面，暂时无法读取这篇笔记。"
        );
        let invalid = anyhow::anyhow!("小红书图文笔记未返回原图");
        assert_eq!(
            resolver_failure_message(Platform::Xiaohongshu, &invalid),
            "未能从此链接解析到可用内容。"
        );
        assert_eq!(
            resolver_failure_message(Platform::Bilibili, &blocked),
            "未能从此链接解析到可用内容。"
        );
    }

    #[tokio::test]
    async fn routed_text_uses_command_body_and_keeps_card_segments() {
        // A blocking keyword stops before resolver/network work for every matched URL.
        let config = ResolverConfig {
            blocked_keywords: vec!["fixture".into()],
            enable_parse_miniapp: true,
            ..ResolverConfig::default()
        };
        let parser = ParserManager::new(config.clone()).unwrap();
        let state = Arc::new(Mutex::new(RuntimeState::default()));
        let limiter = Semaphore::new(0);
        let raw = json!({"raw_message":"自定义https://b23.tv/fixture"});
        let event = Event::new(&raw).with_command_context("自定义", "帮助");
        assert!(matches!(
            run(&state, &limiter, &event, &config, &parser)
                .await
                .unwrap(),
            PluginResponse::Continue
        ));
        let event = Event::new(&raw).with_command_context("自定义", "https://b23.tv/fixture");
        assert!(matches!(
            run(&state, &limiter, &event, &config, &parser)
                .await
                .unwrap(),
            PluginResponse::Stop
        ));
        let raw = json!({"raw_message":"自定义[分享卡片]","message":[
            {"type":"text","data":{"text":"自定义"}},
            {"type":"json","data":{"meta":{"detail_1":{"qqdocurl":"https://b23.tv/fixture"}}}}
        ]});
        let event = Event::new(&raw).with_command_context("自定义", "[分享卡片]");
        assert!(matches!(
            run(&state, &limiter, &event, &config, &parser)
                .await
                .unwrap(),
            PluginResponse::Stop
        ));
        let state = state.lock().unwrap();
        assert_eq!(state.metrics.blocked, 2);
        assert_eq!(state.metrics.attempts, 0);
    }

    #[test]
    fn extracts_url_from_json_card() {
        let event = json!({
            "message": [{
                "type": "json",
                "data": {"meta": {"detail_1": {"qqdocurl": "https://b23.tv/abc&amp;p=2"}}}
            }]
        });
        assert_eq!(
            extract_card_url(&event).as_deref(),
            Some("https://b23.tv/abc&p=2")
        );
    }

    #[test]
    fn unwraps_data_carried_as_escaped_json_string() {
        // QQ 常把整个卡片塞进 data 的字符串里，需要再解析一层才能看到 URL。
        let event = json!({
            "message": [{
                "type": "json",
                "data": {"data": "{\"meta\":{\"news\":{\"jumpUrl\":\"https://b23.tv/xyz\"}}}"}
            }]
        });
        assert_eq!(
            extract_card_url(&event).as_deref(),
            Some("https://b23.tv/xyz")
        );
    }

    #[test]
    fn xiaohongshu_card_keeps_the_note_id_and_all_share_parameters() {
        let url = "https://www.xiaohongshu.com/discovery/item/684a51cd000000002300cafa?xsec_token=fixture%2Btoken%3D&amp;xsec_source=app_share&amp;share_channel=qq";
        let event = json!({"message": [{
            "type": "json", "data": {"data": json!({
                "meta": {"detail_1": {"qqdocurl": url}}
            }).to_string()}
        }]});
        let extracted = extract_card_url(&event).unwrap();
        assert_eq!(extracted, url.replace("&amp;", "&"));
        let matched = crate::resolver::url_policy::match_url(&extracted).unwrap();
        assert_eq!(matched.platform, Platform::Xiaohongshu);
        assert_eq!(
            matched.url.path(),
            "/discovery/item/684a51cd000000002300cafa"
        );
        assert_eq!(
            matched.url.query(),
            Some("xsec_token=fixture%2Btoken%3D&xsec_source=app_share&share_channel=qq")
        );
    }

    #[test]
    fn ignores_non_json_segments_and_missing_message() {
        // 纯文本段不走卡片提取，避免把普通消息里的链接当成卡片链接。
        let text_only =
            json!({"message": [{"type": "text", "data": {"text": "https://b23.tv/a"}}]});
        assert_eq!(extract_card_url(&text_only), None);
        assert_eq!(extract_card_url(&json!({"post_type": "message"})), None);
    }

    #[tokio::test]
    async fn prefixed_command_falls_back_to_reply_snapshot_and_auto_listen_ignores_it() {
        let config = ResolverConfig {
            blocked_keywords: vec!["quoted-fixture".into()],
            ..ResolverConfig::default()
        };
        let parser = ParserManager::new(config.clone()).unwrap();
        let state = Arc::new(Mutex::new(RuntimeState::default()));
        let limiter = Semaphore::new(0);
        let raw = json!({
            "post_type": "message",
            "message_type": "group",
            "raw_message": "url",
            "message": [
                {
                    "type": "reply",
                    "data": {
                        "id": "42",
                        "text": "看看这个 https://b23.tv/quoted-fixture"
                    }
                },
                {"type": "text", "data": {"text": "url"}}
            ]
        });

        // 自动监听（无命令前缀）不回溯被引用消息，避免普通回复触发重复解析。
        let listen_event = Event::new(&raw);
        assert!(matches!(
            run(&state, &limiter, &listen_event, &config, &parser)
                .await
                .unwrap(),
            PluginResponse::Continue
        ));
        assert_eq!(state.lock().unwrap().metrics.blocked, 0);

        // 显式命令前缀回复含链接的消息时，读取宿主补齐的引用快照进入同一解析管线。
        let command_event = Event::new(&raw).with_command_context("url", "");
        assert!(matches!(
            run(&state, &limiter, &command_event, &config, &parser)
                .await
                .unwrap(),
            PluginResponse::Stop
        ));
        assert_eq!(state.lock().unwrap().metrics.blocked, 1);
    }
}
