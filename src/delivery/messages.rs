//! 图文卡片、渲染图片和音视频的消息构造。

use nuono_plugin::{Event, ImageSource, MessageSegment, PluginResponse, SendableMessage};
use serde_json::json;
use tracing::warn;

use crate::download::images::ImageFetcher;
use crate::resolver::{Card, Platform};

/// 带远端图片 URL 的直发消息。正常运行不再使用：URL 的拉取责任会落到聊天
/// 客户端，后端没有外网或代理时整条消息都会失败。保留给测试表达旧约定。
#[cfg(test)]
pub fn card_message(card: &Card) -> Vec<MessageSegment> {
    let mut segments = card_text_segments(card);
    segments.extend(card.image_urls().take(10).map(MessageSegment::image));
    if card.image_urls().count() > 10 {
        segments.push(MessageSegment::text("其余图片请查看原链接。"));
    }
    segments
}

/// 卡片渲染失败时的回退图文。
///
/// 图片由插件自己下载后以字节内嵌，绝不把远端 URL 交给聊天客户端：
/// OneBot 后端常常和宿主不在同一个网络（或没有代理），让它去拉 twimg 只会
/// 让整条 `send_msg` 以 `fetch failed` 失败，连文字一起丢掉。
pub async fn fallback_card_message(card: &Card, proxy: &str) -> SendableMessage {
    let mut segments = card_text_segments(card);
    let images = card.image_urls().take(10).collect::<Vec<_>>();
    if images.is_empty() {
        return segments.into();
    }
    let fetcher = match ImageFetcher::new(proxy) {
        Ok(fetcher) => fetcher,
        Err(error) => {
            warn!(error = %error, "卡片素材下载器不可用，回退为纯文本");
            segments.push(MessageSegment::text(IMAGES_UNAVAILABLE));
            return segments.into();
        }
    };
    // 单张失败只少一张图；全部失败才提示，避免逐张刷提示文字。
    let assets = fetcher.prepare_partial(card).await;
    let mut missing = 0usize;
    for source in images {
        let Some(bytes) = assets.get(source) else {
            missing += 1;
            continue;
        };
        match ImageSource::bytes(bytes.clone()).into_segment().await {
            Ok(segment) => segments.push(segment),
            Err(error) => {
                warn!(error = %error, "回退图片编码失败");
                missing += 1;
            }
        }
    }
    if missing > 0 {
        segments.push(MessageSegment::text(if assets.is_empty() {
            IMAGES_UNAVAILABLE
        } else {
            IMAGES_PARTIALLY_UNAVAILABLE
        }));
    }
    segments.into()
}

const IMAGES_UNAVAILABLE: &str = "图片获取失败，本次仅发送文字，请查看原链接。";
const IMAGES_PARTIALLY_UNAVAILABLE: &str = "部分图片获取失败，可查看原链接。";

/// 正文段：作者、正文、统计和超长截断。
fn card_text_segments(card: &Card) -> Vec<MessageSegment> {
    let mut text = card.text();
    let metadata = card.metadata();
    if metadata.platform == Some(Platform::Twitter) {
        if let Some(author) = metadata.author.as_deref() {
            text = format!("{author}\n{text}");
        }
        if let Some(stats) = super::gallery::statistics_text(card) {
            text.push('\n');
            text.push_str(&stats);
        }
    }
    let text = if text.chars().count() > 4000 {
        format!(
            "{}\n…内容较长，请查看原链接",
            text.chars().take(4000).collect::<String>()
        )
    } else {
        text
    };
    if text.is_empty() {
        Vec::new()
    } else {
        vec![MessageSegment::text(text)]
    }
}

/// 通过 SDK 字节图片发送，不依赖聊天客户端访问宿主的本地文件目录。
#[cfg(test)]
pub async fn image_reply(event: &Event<'_>, bytes: Vec<u8>) -> anyhow::Result<PluginResponse> {
    reply_message(event, image_message(bytes).await?)
}

pub async fn image_message(bytes: Vec<u8>) -> anyhow::Result<SendableMessage> {
    let image = ImageSource::bytes(bytes).into_segment().await?;
    Ok(vec![image].into())
}

pub fn reply_message(
    event: &Event<'_>,
    message: SendableMessage,
) -> anyhow::Result<PluginResponse> {
    let target = event.message_target()?;
    let mut action = nuono_plugin::api::routed::build_send_msg_action(
        &target.route.platform,
        &target,
        &message,
    )?;
    let params = action["params"]
        .as_object_mut()
        .expect("SDK send action has params");
    for key in [
        "message_type",
        "user_id",
        "group_id",
        "channel_id",
        "guild_id",
        "chat_id",
        "openid",
        "group_openid",
        "event_id",
        "qq_target_type",
        "message_id",
        "reply_context",
    ] {
        if let Some(value) = event.raw().get(key).or_else(|| {
            event
                .raw()
                .get("reply_context")
                .and_then(|context| context.get(key))
        }) {
            params
                .entry(key.to_owned())
                .or_insert_with(|| value.clone());
        }
    }
    action["reply_current"] = json!(false);
    Ok(PluginResponse::Reply(action))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_comes_first_then_images_in_order() {
        let card = Card::new()
            .line("标题")
            .image("https://cdn.example/1.jpg")
            .image("https://cdn.example/2.jpg");
        let encoded = SendableMessage::from(card_message(&card)).to_json();
        assert_eq!(encoded[0]["type"], "text");
        assert_eq!(encoded[0]["data"]["text"], "标题");
        assert_eq!(encoded[1]["data"]["file"], "https://cdn.example/1.jpg");
        assert_eq!(encoded[2]["data"]["file"], "https://cdn.example/2.jpg");
    }

    #[test]
    fn image_only_card_emits_no_empty_text_segment() {
        let encoded = SendableMessage::from(card_message(
            &Card::new().image("https://cdn.example/1.jpg"),
        ))
        .to_json();
        assert_eq!(encoded.as_array().unwrap().len(), 1);
        assert_eq!(encoded[0]["type"], "image");
    }

    #[tokio::test]
    async fn fallback_never_hands_remote_urls_to_the_chat_client() {
        // 不可达的代理端口：素材全部取不到，只剩文字和提示。
        let card = Card::new()
            .line("正文")
            .image("https://pbs.twimg.com/media/cover.jpg");
        let encoded = fallback_card_message(&card, "http://127.0.0.1:1")
            .await
            .to_json();
        let segments = encoded.as_array().unwrap();
        assert_eq!(segments.len(), 2, "{segments:?}");
        assert_eq!(segments[0]["data"]["text"], "正文");
        assert_eq!(segments[1]["data"]["text"], IMAGES_UNAVAILABLE);
        assert!(!encoded.to_string().contains("pbs.twimg.com"));
    }

    #[tokio::test]
    async fn fallback_embeds_fetched_images_as_bytes() {
        // 真实 PNG：SDK 会校验格式，占位字节会被当成坏图拒绝。
        use ::image::ImageEncoder;
        let mut png = Vec::new();
        ::image::codecs::png::PngEncoder::new(&mut png)
            .write_image(&[255, 0, 0], 1, 1, ::image::ColorType::Rgb8.into())
            .unwrap();
        // 仅回复固定图片的本地代理，不进行任何转发或外网访问。
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut request).await;
            let mut response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                png.len()
            )
            .into_bytes();
            response.extend_from_slice(&png);
            tokio::io::AsyncWriteExt::write_all(&mut socket, &response)
                .await
                .unwrap();
        });
        let card = Card::new().line("正文").image("http://8.8.8.8/cover.png");
        let encoded = fallback_card_message(&card, &proxy).await.to_json();
        let segments = encoded.as_array().unwrap();
        assert_eq!(segments.len(), 2, "{segments:?}");
        assert_eq!(segments[0]["data"]["text"], "正文");
        assert_eq!(segments[1]["type"], "image");
        assert!(
            segments[1]["data"]["file"]
                .as_str()
                .is_some_and(|file| file.starts_with("base64://")),
            "{segments:?}"
        );
        assert!(!encoded.to_string().contains("8.8.8.8"));
    }

    #[test]
    fn unquoted_replies_preserve_native_routes_ids_and_passive_reply_context() {
        for platform in ["onebot", "qq_official"] {
            let raw = json!({
                "route": nuono_plugin::RuntimeBotRoute::new(platform, "instance:01", "bot:0001"),
                "message_type":"group", "group_id":"group:0002", "user_id":"user:0003",
                "message_id":"message:0004", "reply_context": {"event_id":"event:0005", "group_openid":"group:0002"}
            });
            let PluginResponse::Reply(action) =
                reply_message(&Event::new(&raw), "解析结果".into()).unwrap()
            else {
                unreachable!()
            };
            assert_eq!(action["reply_current"], false);
            assert_eq!(action["params"]["group_id"], "group:0002");
            assert_eq!(action["params"]["message_id"], "message:0004");
            assert_eq!(action["params"]["event_id"], "event:0005");
            assert_eq!(action["params"]["group_openid"], "group:0002");
            assert_eq!(action["params"]["message"][0]["type"], "text");
            assert_eq!(action["params"]["message"][0]["data"]["text"], "解析结果");
        }
    }
}
