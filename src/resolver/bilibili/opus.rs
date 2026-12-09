//! 身份绑定的 B 站图文：完整分享页优先，动态接口只作为明确的内容降级来源。

use std::sync::OnceLock;

use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::Value;
use url::Url;

use super::mapping::{normalize_avatar_url, normalize_url};
use crate::resolver::{
    Card, CardMetadata, CardPoster, Platform, ResolvedContent,
    fetch::FetchedPage,
    url_policy::{validate_platform_url, validate_public_url},
};

pub(super) const PC_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Debug, Clone)]
pub(crate) struct OpusContent {
    card: Card,
}

impl ResolvedContent for OpusContent {
    fn card(&self) -> Card {
        self.card.clone()
    }
}

pub(super) fn map_page(page: &FetchedPage, expected_id: u64) -> Result<OpusContent> {
    validate_platform_url(&page.url, Platform::Bilibili)?;
    ensure!(
        page.url.path().trim_matches('/') == format!("opus/{expected_id}"),
        "B站图文分享页跳转到其他内容"
    );
    map_state(&parse_state(&page.html)?, expected_id)
}

fn parse_state(html: &str) -> Result<Value> {
    static SCRIPTS: OnceLock<Regex> = OnceLock::new();
    static ASSIGNMENT: OnceLock<Regex> = OnceLock::new();
    let scripts = SCRIPTS.get_or_init(|| {
        Regex::new(r"(?is)<script\b[^>]*>(.*?)</script\s*>").expect("static opus script regex")
    });
    let assignment = ASSIGNMENT.get_or_init(|| {
        Regex::new(r"window\s*\.\s*__INITIAL_STATE__\s*=").expect("static opus state regex")
    });
    for script in scripts.captures_iter(html) {
        let body = script.get(1).context("B站图文状态脚本为空")?.as_str();
        if let Some(found) = assignment.find(body) {
            let state = serde_json::Deserializer::from_str(&body[found.end()..])
                .into_iter::<Value>()
                .next()
                .context("B站图文状态为空")?
                .context("B站图文状态不是可识别的 JSON")?;
            ensure!(state.is_object(), "B站图文状态不是对象");
            return Ok(state);
        }
    }
    bail!("B站图文分享页未返回作品状态")
}

fn map_state(state: &Value, expected_id: u64) -> Result<OpusContent> {
    let expected = expected_id.to_string();
    ensure!(expected_id > 0, "B站图文 ID 无效");
    ensure!(
        state.get("isPreview").and_then(Value::as_bool) != Some(true)
            && state.get("fallback").and_then(Value::as_bool) != Some(true)
            && state
                .pointer("/fallback/id")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
            && state
                .pointer("/fallback/type")
                .and_then(Value::as_u64)
                .is_none_or(|value| value == 0),
        "B站图文分享页只返回了预览或降级内容"
    );
    let detail = state.get("detail").context("B站图文缺少完整作品详情")?;
    ensure!(
        state.get("id").and_then(Value::as_str) == Some(expected.as_str())
            && detail.get("id_str").and_then(Value::as_str) == Some(expected.as_str()),
        "B站图文作品 ID 与请求不匹配"
    );
    ensure!(
        detail.get("visible").and_then(Value::as_bool) != Some(false)
            && detail
                .pointer("/basic/is_only_fans")
                .and_then(Value::as_bool)
                != Some(true),
        "B站图文作品不可见"
    );
    let modules = detail
        .get("modules")
        .and_then(Value::as_array)
        .context("B站图文模块缺失或格式不完整")?;
    for module in modules {
        ensure!(
            !matches!(
                module.get("module_type").and_then(Value::as_str),
                Some("MODULE_TYPE_BLOCKED" | "MODULE_TYPE_ITEM_NULL" | "MODULE_TYPE_PAYWALL")
            ) && ["module_blocked", "module_item_null", "module_paywall"]
                .into_iter()
                .all(|key| module.get(key).is_none_or(Value::is_null)),
            "B站图文作品不可访问或需要额外权限"
        );
    }
    let content =
        module(modules, "MODULE_TYPE_CONTENT", "module_content")?.context("B站图文缺少正文模块")?;
    let paragraphs = content
        .get("paragraphs")
        .and_then(Value::as_array)
        .context("B站图文正文段落缺失")?;
    let mut text = Vec::new();
    let mut images = Vec::new();
    for paragraph in paragraphs {
        match paragraph.get("para_type").and_then(Value::as_u64) {
            Some(1) => {
                let nodes = paragraph
                    .pointer("/text/nodes")
                    .and_then(Value::as_array)
                    .context("B站图文文字段落不完整")?;
                let mut line = String::new();
                for node in nodes {
                    let words = match node.get("type").and_then(Value::as_str) {
                        Some("TEXT_NODE_TYPE_WORD") => node.pointer("/word/words"),
                        Some("TEXT_NODE_TYPE_RICH") => node.pointer("/rich/text"),
                        _ => bail!("B站图文含暂不支持的正文节点"),
                    }
                    .and_then(Value::as_str)
                    .context("B站图文正文节点缺少文字")?;
                    line.push_str(words);
                }
                if !line.trim().is_empty() {
                    text.push(line);
                }
            }
            Some(2) => {
                let pictures = paragraph
                    .pointer("/pic/pics")
                    .and_then(Value::as_array)
                    .context("B站图文图片段落不完整")?;
                images.extend(picture_urls(pictures, "url")?);
            }
            _ => bail!("B站图文含暂不支持的正文段落"),
        }
    }
    let title = module(modules, "MODULE_TYPE_TITLE", "module_title")?
        .and_then(|title| text_field(title, "text"));
    let author = module(modules, "MODULE_TYPE_AUTHOR", "module_author")?;
    let stats = module(modules, "MODULE_TYPE_STAT", "module_stat")?;
    build_content(title, text.join("\n"), images, author, stats, expected_id)
}

fn module<'a>(modules: &'a [Value], kind: &str, key: &str) -> Result<Option<&'a Value>> {
    let mut selected = None;
    for value in modules {
        if value.get("module_type").and_then(Value::as_str) == Some(kind) {
            ensure!(selected.is_none(), "B站图文模块重复");
            selected = Some(
                value
                    .get(key)
                    .filter(|value| value.is_object())
                    .context("B站图文模块内容缺失")?,
            );
        }
    }
    Ok(selected)
}

pub(super) fn map_dynamic(data: &Value, expected_id: u64) -> Result<OpusContent> {
    let expected = expected_id.to_string();
    let item = data.get("item").context("B站动态接口未返回作品")?;
    ensure!(
        expected_id > 0 && item.get("id_str").and_then(Value::as_str) == Some(expected.as_str()),
        "B站图文作品 ID 与请求不匹配"
    );
    ensure!(
        item.get("visible").and_then(Value::as_bool) == Some(true),
        "B站图文作品不可见"
    );
    ensure!(
        matches!(
            item.get("type").and_then(Value::as_str),
            Some("DYNAMIC_TYPE_ARTICLE" | "DYNAMIC_TYPE_DRAW" | "DYNAMIC_TYPE_WORD")
        ) && item.pointer("/basic/is_only_fans").and_then(Value::as_bool) != Some(true),
        "B站图文接口返回了不支持或需要额外权限的作品"
    );
    ensure!(
        item.get("orig").is_none_or(Value::is_null)
            && item.get("type").and_then(Value::as_str) != Some("DYNAMIC_TYPE_FORWARD"),
        "B站图文接口返回了转发作品"
    );
    let modules = item
        .get("modules")
        .filter(|value| value.is_object())
        .context("B站动态作品模块缺失")?;
    ensure!(
        ["module_blocked", "module_item_null", "module_paywall"]
            .into_iter()
            .all(|key| modules.get(key).is_none_or(Value::is_null)),
        "B站图文作品不可访问或需要额外权限"
    );
    let dynamic = modules
        .get("module_dynamic")
        .filter(|value| value.is_object())
        .context("B站动态正文模块缺失")?;
    let mut title = None;
    let (body, images) = match dynamic.pointer("/major/type").and_then(Value::as_str) {
        Some("MAJOR_TYPE_OPUS") => {
            let opus = dynamic
                .pointer("/major/opus")
                .filter(|value| value.is_object())
                .context("B站图文摘要内容缺失")?;
            title = text_field(opus, "title");
            let pictures = opus
                .get("pics")
                .and_then(Value::as_array)
                .context("B站图文摘要缺少作品图片列表")?;
            let images = picture_urls(pictures, "url")?;
            let summary = opus
                .get("summary")
                .filter(|value| value.is_object())
                .context("B站图文摘要正文缺失")?;
            let abbreviated = summary.get("has_more").and_then(Value::as_bool) == Some(true);
            ensure!(
                !abbreviated || !images.is_empty(),
                "B站图文接口只返回了不完整摘要，需要完整作品页面"
            );
            let body = text_field(summary, "text").unwrap_or_default();
            let body = if abbreviated {
                format!("仅取得公开摘要。\n\n{body}")
            } else {
                body
            };
            (body, images)
        }
        Some("MAJOR_TYPE_DRAW") => {
            let pictures = dynamic
                .pointer("/major/draw/items")
                .and_then(Value::as_array)
                .context("B站动态缺少作品图片列表")?;
            let images = picture_urls(pictures, "src")?;
            ensure!(!images.is_empty(), "B站动态未返回作品原图");
            (
                dynamic
                    .pointer("/desc/text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                images,
            )
        }
        None if item.get("type").and_then(Value::as_str) == Some("DYNAMIC_TYPE_WORD") => (
            dynamic
                .pointer("/desc/text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            Vec::new(),
        ),
        _ => bail!("B站图文接口未返回可识别的作品内容"),
    };
    build_content(
        title,
        body,
        images,
        modules.get("module_author"),
        modules.get("module_stat"),
        expected_id,
    )
}

fn picture_urls(pictures: &[Value], key: &str) -> Result<Vec<String>> {
    pictures
        .iter()
        .map(|picture| {
            let source = picture
                .get(key)
                .and_then(Value::as_str)
                .context("B站图文图片缺少原始地址")?;
            image_url(source).context("B站图文图片地址不可用")
        })
        .collect()
}

fn image_url(value: &str) -> Option<String> {
    let normalized = normalize_url(value.trim());
    let url = Url::parse(&normalized).ok()?;
    validate_public_url(&url).ok()?;
    if url.scheme() == "http"
        && url
            .host_str()
            .is_some_and(|host| host.ends_with(".hdslb.com"))
    {
        return Some(normalized.replacen("http:", "https:", 1));
    }
    Some(normalized)
}

fn build_content(
    title: Option<String>,
    body: String,
    images: Vec<String>,
    author: Option<&Value>,
    stats: Option<&Value>,
    id: u64,
) -> Result<OpusContent> {
    ensure!(
        !body.trim().is_empty() || !images.is_empty(),
        "B站图文作品正文为空"
    );
    let poster = stats.map(|stats| CardPoster {
        like_count: count(stats.pointer("/like/count")),
        comment_count: count(stats.pointer("/comment/count")),
        share_count: count(stats.pointer("/forward/count")),
        coin_count: count(stats.pointer("/coin/count")),
        favorite_count: count(stats.pointer("/favorite/count")),
        ..Default::default()
    });
    let metadata = CardMetadata {
        platform: Some(Platform::Bilibili),
        author: author.and_then(|author| text_field(author, "name")),
        avatar_url: author
            .and_then(|author| text_field(author, "face"))
            .and_then(|face| avatar_url(&face)),
        published_at: author
            .and_then(|author| count(author.get("pub_ts")))
            .and_then(|value| i64::try_from(value).ok())
            .filter(|value| *value > 0),
        source_url: Some(format!("https://www.bilibili.com/opus/{id}")),
        gallery: !images.is_empty(),
        poster,
        ..Default::default()
    };
    Ok(OpusContent {
        card: Card::new()
            .with_metadata(metadata)
            .line(title.unwrap_or_else(|| "B站图文".to_owned()))
            .line(body)
            .images(images),
    })
}

fn text_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
}

fn avatar_url(value: &str) -> Option<String> {
    let normalized = normalize_avatar_url(value.trim());
    validate_public_url(&Url::parse(&normalized).ok()?).ok()?;
    Some(normalized)
}

fn count(value: Option<&Value>) -> Option<u64> {
    let value = value?;
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: u64 = 1257833493956657155;
    const ORIGINALS: [&str; 3] = [
        "https://i0.hdslb.com/bfs/new_dyn/7a17cecc987594c584debe7e18edf7e41808218270.jpg",
        "https://i0.hdslb.com/bfs/new_dyn/1982923930283e4fc7387de4b001a5471808218270.jpg",
        "https://i0.hdslb.com/bfs/new_dyn/25a06b86ead828e4d15b1ab71d3447d51808218270.jpg",
    ];

    fn state_fixture() -> Value {
        serde_json::from_str(include_str!(
            "../../../tests/fixtures/bilibili-opus-page-state.json"
        ))
        .unwrap()
    }

    fn summary_fixture() -> Value {
        serde_json::from_str(include_str!(
            "../../../tests/fixtures/bilibili-opus-summary.json"
        ))
        .unwrap()
    }

    fn page(state: &Value) -> FetchedPage {
        FetchedPage {
            url: Url::parse(&format!("https://www.bilibili.com/opus/{ID}")).unwrap(),
            html: format!("<script>window.__INITIAL_STATE__={state};window.after=true;</script>"),
        }
    }

    fn body_module(state: &mut Value) -> &mut Value {
        state["detail"]["modules"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|module| module["module_type"] == "MODULE_TYPE_CONTENT")
            .unwrap()
            .get_mut("module_content")
            .unwrap()
    }

    fn summary_with_pictures() -> Value {
        let mut data = summary_fixture();
        data["item"]["modules"]["module_dynamic"]["major"]["opus"]["pics"] =
            json!(ORIGINALS.map(|url| json!({"url": url})));
        data
    }

    #[test]
    fn full_article_maps_real_photos_in_order_and_uses_their_own_modules() {
        let mut state = state_fixture();
        state["detail"]["modules"]
            .as_array_mut()
            .unwrap()
            .rotate_left(1);
        let card = map_page(&page(&state), ID).unwrap().card();
        assert_eq!(card.image_urls().collect::<Vec<_>>(), ORIGINALS);
        assert!(card.is_gallery());
        assert_eq!(card.metadata().author.as_deref(), Some("万人僻易"));
        assert_eq!(card.metadata().published_at, Some(1791700582));
        assert_eq!(
            card.metadata().avatar_url.as_deref(),
            Some("https://i0.hdslb.com/bfs/face/member/noface.jpg@256w_256h_1c.webp")
        );
        let text = crate::delivery::gallery_text(&card);
        assert!(text.starts_with("鸣潮线下"));
        assert_eq!(text.matches("#鸣潮美术设定集#").count(), 1);
        assert_eq!(text.matches("#库洛游戏周边#").count(), 1);
        assert!(!text.contains("[图片]"));
        assert!(!text.contains("仅取得公开摘要"));
        assert!(!text.contains("https://www.bilibili.com/opus/"));
        let stats = card.metadata().poster.as_ref().unwrap();
        assert_eq!(stats.like_count, Some(1));
        assert_eq!(stats.comment_count, Some(0));
        assert_eq!(stats.favorite_count, Some(0));
        assert_eq!(stats.share_count, Some(0));
        assert!(card.metadata().video_cover_url.is_none());
    }

    #[test]
    fn single_photo_is_still_an_original_gallery() {
        let mut state = state_fixture();
        let first = body_module(&mut state)["paragraphs"][0].clone();
        body_module(&mut state)["paragraphs"] = json!([first]);
        let card = map_state(&state, ID).unwrap().card();
        assert_eq!(card.image_urls().collect::<Vec<_>>(), [ORIGINALS[0]]);
        assert!(card.is_gallery());
        assert!(!crate::delivery::gallery_text(&card).contains("bilibili.com/opus/"));
    }

    #[test]
    fn full_opus_does_not_collect_avatars_share_covers_emotes_or_recommendations() {
        let mut state = state_fixture();
        state["recommendations"] =
            json!({"pics": [{"url": "https://cdn.example/recommended.jpg"}]});
        state["detail"]["modules"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "module_type": "MODULE_TYPE_BOTTOM",
                "module_bottom": {"share_info": {"pic": "https://cdn.example/share-cover.jpg"}}
            }));
        body_module(&mut state)["paragraphs"][3]["text"]["nodes"][0]["rich"]["emoji"] =
            json!({"url": "https://cdn.example/emote.png"});
        let card = map_state(&state, ID).unwrap().card();
        assert_eq!(card.image_urls().collect::<Vec<_>>(), ORIGINALS);
        assert!(card.image_urls().all(|url| !url.contains("@256w")));
    }

    #[test]
    fn full_opus_rejects_mismatched_hidden_preview_and_blocked_content() {
        for path in ["/id", "/detail/id_str"] {
            let mut state = state_fixture();
            *state.pointer_mut(path).unwrap() = json!((ID + 1).to_string());
            assert!(map_state(&state, ID).is_err());
        }
        let mut state = state_fixture();
        state["detail"]["visible"] = json!(false);
        assert!(map_state(&state, ID).is_err());
        for field in ["isPreview", "fallback"] {
            let mut state = state_fixture();
            state[field] = json!(true);
            assert!(map_state(&state, ID).is_err());
        }
        let mut state = state_fixture();
        state["fallback"] = json!({"id": ID.to_string(), "type": 1});
        assert!(map_state(&state, ID).is_err());
        for (kind, field) in [
            ("MODULE_TYPE_BLOCKED", "module_blocked"),
            ("MODULE_TYPE_ITEM_NULL", "module_item_null"),
            ("MODULE_TYPE_PAYWALL", "module_paywall"),
        ] {
            let mut state = state_fixture();
            state["detail"]["modules"]
                .as_array_mut()
                .unwrap()
                .push(json!({
                    "module_type": kind, (field): {"message": "不可用"}
                }));
            assert!(map_state(&state, ID).is_err());
        }
        let mut input = page(&state_fixture());
        input.url = Url::parse(&format!("https://www.bilibili.com/opus/{}", ID + 1)).unwrap();
        assert!(map_page(&input, ID).is_err());
        input.html = "<script>window.__INITIAL_STATE__=fetch('/secret')</script>".into();
        assert!(parse_state(&input.html).is_err());
    }

    #[test]
    fn full_opus_requires_unique_available_content_modules_and_public_originals() {
        let mut state = state_fixture();
        let content = state["detail"]["modules"][2].clone();
        state["detail"]["modules"]
            .as_array_mut()
            .unwrap()
            .push(content);
        assert!(map_state(&state, ID).is_err());
        let mut state = state_fixture();
        body_module(&mut state)["paragraphs"] = json!([]);
        assert!(map_state(&state, ID).is_err());
        for url in [
            "file:///private/image.jpg",
            "http://127.0.0.1/image.jpg",
            "https://user:secret@i0.hdslb.com/bfs/new_dyn/image.jpg",
        ] {
            let mut state = state_fixture();
            body_module(&mut state)["paragraphs"][0]["pic"]["pics"][0]["url"] = json!(url);
            assert!(map_state(&state, ID).is_err());
        }
    }

    #[test]
    fn full_text_article_does_not_fabricate_a_gallery() {
        let mut state = state_fixture();
        body_module(&mut state)["paragraphs"] = json!([{
            "para_type": 1, "text": {"nodes": [
                {"type": "TEXT_NODE_TYPE_WORD", "word": {"words": "正文第一句"}},
                {"type": "TEXT_NODE_TYPE_RICH", "rich": {"text": "#公开话题#"}}
            ]}
        }]);
        let card = map_state(&state, ID).unwrap().card();
        assert!(!card.is_gallery());
        assert_eq!(card.image_urls().count(), 0);
        assert_eq!(card.text(), "鸣潮线下\n正文第一句#公开话题#");
    }

    #[test]
    fn real_api_image_placeholders_are_not_a_complete_article() {
        let mut data = summary_fixture();
        assert!(map_dynamic(&data, ID).is_err());
        data["recommendations"] = json!({"pics": ORIGINALS});
        data["item"]["modules"]["module_dynamic"]["major"]["opus"]["covers"] = json!(ORIGINALS);
        assert!(map_dynamic(&data, ID).is_err());
    }

    #[test]
    fn api_excerpt_with_explicit_photos_keeps_them_and_labels_the_public_summary() {
        let data = summary_with_pictures();
        let card = map_dynamic(&data, ID).unwrap().card();
        assert_eq!(card.image_urls().collect::<Vec<_>>(), ORIGINALS);
        assert!(card.is_gallery());
        let text = crate::delivery::gallery_text(&card);
        assert!(text.starts_with("鸣潮线下\n仅取得公开摘要。"));
        assert_eq!(text.matches("鸣潮线下").count(), 1);
        assert!(text.contains("仅取得公开摘要。"));
        assert!(!text.contains("bilibili.com/opus/"));
    }

    #[test]
    fn api_bound_draw_and_complete_text_map_without_summary_node_duplicates() {
        let mut data = summary_fixture();
        data["item"]["type"] = json!("DYNAMIC_TYPE_DRAW");
        data["item"]["modules"]["module_dynamic"] = json!({
            "desc": {"text": "图文正文"},
            "major": {"type": "MAJOR_TYPE_DRAW", "draw": {
                "items": ORIGINALS.map(|src| json!({"src": src}))
            }}
        });
        let card = map_dynamic(&data, ID).unwrap().card();
        assert_eq!(card.image_urls().collect::<Vec<_>>(), ORIGINALS);
        assert_eq!(card.text().matches("图文正文").count(), 1);
        data["item"]["type"] = json!("DYNAMIC_TYPE_WORD");
        data["item"]["modules"]["module_dynamic"] =
            json!({"desc": {"text": "完整纯文字"}, "major": null});
        let card = map_dynamic(&data, ID).unwrap().card();
        assert!(!card.is_gallery());
        assert_eq!(card.image_urls().count(), 0);
        assert_eq!(card.text(), "B站图文\n完整纯文字");
        let mut data = summary_fixture();
        let summary = &mut data["item"]["modules"]["module_dynamic"]["major"]["opus"]["summary"];
        summary["has_more"] = json!(false);
        summary["text"] = json!("完整正文");
        summary["rich_text_nodes"] = json!([{"text": "不应重复收集的摘要节点"}]);
        let card = map_dynamic(&data, ID).unwrap().card();
        assert!(!card.is_gallery());
        assert_eq!(card.text().matches("完整正文").count(), 1);
        assert!(!card.text().contains("不应重复收集"));
    }

    #[test]
    fn api_does_not_bypass_identity_visibility_forward_or_access_restrictions() {
        for (path, value) in [
            ("/item/id_str", json!((ID + 1).to_string())),
            ("/item/visible", json!(false)),
            ("/item/type", json!("DYNAMIC_TYPE_FORWARD")),
        ] {
            let mut data = summary_with_pictures();
            *data.pointer_mut(path).unwrap() = value;
            assert!(map_dynamic(&data, ID).is_err());
        }
        let mut data = summary_with_pictures();
        data["item"]["orig"] = json!({"id_str": (ID + 1).to_string()});
        assert!(map_dynamic(&data, ID).is_err());
        for field in ["module_blocked", "module_item_null", "module_paywall"] {
            let mut data = summary_with_pictures();
            data["item"]["modules"][field] = json!({"message": "不可用"});
            assert!(map_dynamic(&data, ID).is_err());
        }
    }

    #[test]
    fn original_photo_urls_keep_signatures_and_never_use_avatar_processing() {
        let source =
            "http://i0.hdslb.com/bfs/new_dyn/original.jpg?token=AbC%2Bdef%2Fghi%3D&expires=123";
        assert_eq!(
            image_url(source).as_deref(),
            Some(
                "https://i0.hdslb.com/bfs/new_dyn/original.jpg?token=AbC%2Bdef%2Fghi%3D&expires=123"
            )
        );
        assert_eq!(
            image_url("https://cdn.example/original.jpg@keep-source.webp").as_deref(),
            Some("https://cdn.example/original.jpg@keep-source.webp")
        );
        let signed_avatar = "http://i0.hdslb.com/bfs/face/avatar.jpg?token=AbC%2Bdef%2Fghi%3D";
        assert_eq!(avatar_url(signed_avatar).as_deref(), Some(signed_avatar));
    }
}
