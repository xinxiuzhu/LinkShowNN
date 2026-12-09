use std::sync::OnceLock;

use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use url::Url;

use super::content::AcFunContent;
use crate::resolver::{MediaInfo, Platform, page::strip_html, url_policy};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Target {
    pub douga_id: String,
    pub part: usize,
}

impl Target {
    pub fn parse(url: &Url) -> Result<Self> {
        url_policy::validate_platform_url(url, Platform::AcFun)?;
        let id = url
            .path()
            .trim_end_matches('/')
            .strip_prefix("/v/ac")
            .context("当前仅支持 AcFun 视频链接（/v/ac…）")?;
        let (id, part) = id.split_once('_').unwrap_or((id, "1"));
        ensure!(
            !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()) && id != "0",
            "AcFun 稿件编号无效"
        );
        let part: usize = part.parse().context("AcFun 分 P 编号无效")?;
        ensure!(part > 0, "AcFun 分 P 编号无效");
        Ok(Self {
            douga_id: id.to_owned(),
            part,
        })
    }

    fn source_url(&self) -> String {
        if self.part > 1 {
            format!("https://www.acfun.cn/v/ac{}_{}", self.douga_id, self.part)
        } else {
            format!("https://www.acfun.cn/v/ac{}", self.douga_id)
        }
    }
}

/// JSON 反序列化器读取一份对象后即停止，不把后续 JavaScript 当作数据执行。
fn page_state(html: &str) -> Result<Value> {
    static ASSIGNMENT: OnceLock<Regex> = OnceLock::new();
    let assignment = ASSIGNMENT.get_or_init(|| Regex::new(r"window\.videoInfo\s*=\s*").unwrap());
    let start = assignment
        .find(html)
        .context("AcFun 公开页面未返回可用视频内容")?
        .end();
    let mut json = serde_json::Deserializer::from_str(&html[start..]);
    let state = Value::deserialize(&mut json).context("AcFun 视频页面状态格式无效")?;
    ensure!(state.is_object(), "AcFun 视频页面状态格式无效");
    Ok(state)
}

fn nonempty(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn number(value: Option<&Value>) -> Option<u64> {
    value.and_then(|value| value.as_u64().or_else(|| value.as_str()?.parse().ok()))
}

fn id(value: Option<&Value>) -> Option<String> {
    number(value)
        .filter(|value| *value > 0)
        .map(|value| value.to_string())
}

fn media_url(value: Option<&Value>) -> Option<String> {
    let original = nonempty(value)?;
    let normalized = if original.starts_with("//") {
        format!("https:{original}")
    } else {
        original
    };
    let url = Url::parse(&normalized).ok()?;
    url_policy::validate_public_url(&url).ok()?;
    Some(normalized)
}

fn avatar(state: &Value) -> Option<String> {
    [
        "/user/userHeadImgInfo/thumbnailImageCdnUrl",
        "/user/userHeadImgInfo/thumbnailImage/cdnUrls/0/url",
        "/user/headUrl",
        "/user/headCdnUrls/0/url",
    ]
    .into_iter()
    .find_map(|path| media_url(state.pointer(path)))
    // avatarImage / avatarFrame* 是头像框，不是 UP 主头像。
}

#[derive(Debug)]
struct Stream {
    height: Option<u32>,
    urls: Vec<String>,
    cache_rendition: Option<String>,
}

/// 播放清单的真实 videoId 与 representation ID 绑定转码版本，尺寸和编码等
/// 区分同一视频的不同流。未知规格保留下载能力，缓存层改用精确源身份。
fn cache_rendition(play: &Value, set: &Value, item: &Value) -> Option<String> {
    let video_id = nonempty(play.get("videoId"))?;
    let representation = item.get("id")?;
    if representation.as_u64().is_none() && nonempty(Some(representation)).is_none() {
        return None;
    }
    number(item.get("width")).filter(|width| *width > 0)?;
    number(item.get("height")).filter(|height| *height > 0)?;
    let mut spec = serde_json::Map::new();
    for field in [
        "id",
        "width",
        "height",
        "codecs",
        "codec",
        "frameRate",
        "maxBitrate",
        "avgBitrate",
        "qualityType",
        "hdrType",
        "comment",
    ] {
        if let Some(value) = item.get(field) {
            spec.insert(field.to_owned(), value.clone());
        }
    }
    Some(
        serde_json::json!({
            "transport": "hls", "video_id": video_id, "adaptation_id": set.get("id"),
            "duration": set.get("duration"), "representation": spec,
        })
        .to_string(),
    )
}

fn streams(video: &Value) -> Vec<Stream> {
    let Some(play) = video.get("ksPlayJson") else {
        return Vec::new();
    };
    let json = match play {
        Value::String(text) => serde_json::from_str(text).ok(),
        Value::Object(_) => Some(play.clone()),
        _ => None,
    };
    let Some(json) = json else {
        return Vec::new();
    };
    json.get("adaptationSet")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|set| {
            set.get("representation")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(move |item| (set, item))
        })
        .filter_map(|(set, item)| {
            let urls = std::iter::once(item.get("url"))
                .chain(
                    item.get("backupUrl")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .map(Some),
                )
                .filter_map(media_url)
                .filter(|url| {
                    Url::parse(url)
                        .is_ok_and(|url| url.path().to_ascii_lowercase().ends_with(".m3u8"))
                })
                .fold(Vec::new(), |mut urls, url| {
                    if !urls.contains(&url) {
                        urls.push(url);
                    }
                    urls
                });
            if urls.is_empty() {
                return None;
            }
            let height = number(item.get("height"))
                .and_then(|height| u32::try_from(height).ok())
                .filter(|height| *height > 0)
                .or_else(|| {
                    nonempty(item.get("qualityType"))
                        .or_else(|| nonempty(item.get("qualityLabel")))?
                        .trim_end_matches(['p', 'P'])
                        .parse::<u32>()
                        .ok()
                        .filter(|height| *height > 0)
                });
            Some(Stream {
                height,
                urls,
                cache_rendition: cache_rendition(&json, set, item),
            })
        })
        .collect()
}

fn choose_stream(streams: &[Stream], target: u32) -> Option<&Stream> {
    streams
        .iter()
        .filter(|stream| stream.height.is_some_and(|height| height <= target))
        .min_by_key(|stream| std::cmp::Reverse(stream.height))
        .or_else(|| {
            streams
                .iter()
                .filter(|stream| stream.height.is_some())
                .min_by_key(|stream| stream.height)
        })
        .or_else(|| streams.first())
}

pub(super) fn parse(html: &str, target: &Target, quality: u32) -> Result<AcFunContent> {
    let state = page_state(html)?;
    ensure!(
        id(state.get("dougaId")).as_deref() == Some(target.douga_id.as_str()),
        "AcFun 页面稿件编号与分享链接不一致"
    );
    let list = state
        .get("videoList")
        .and_then(Value::as_array)
        .context("AcFun 页面未返回视频分 P 列表")?;
    let selected = list
        .get(target.part - 1)
        .context("AcFun 视频不存在所选分 P")?;
    let selected_id = id(selected.get("id")).context("AcFun 分 P 视频编号无效")?;
    let video = state
        .get("currentVideoInfo")
        .context("AcFun 页面未返回当前分 P 视频内容")?;
    ensure!(
        id(video.get("id")).as_deref() == Some(selected_id.as_str())
            && id(state.get("currentVideoId")).as_deref() == Some(selected_id.as_str()),
        "AcFun 页面返回了其他分 P 的播放内容"
    );
    let title = nonempty(state.get("title")).context("AcFun 页面未返回视频标题")?;
    let title = if target.part > 1 {
        let part_title = nonempty(selected.get("title")).unwrap_or_default();
        format!("{title}\n分P{}: {part_title}", target.part)
    } else {
        title
    };
    let streams = streams(video);
    let stream = choose_stream(&streams, quality);
    let media = MediaInfo {
        title: Some(title),
        description: nonempty(state.get("description")).map(|description| strip_html(&description)),
        cover_url: media_url(state.get("coverUrl"))
            .or_else(|| media_url(state.pointer("/coverCdnUrls/0/url"))),
        video_url: stream.and_then(|stream| stream.urls.first()).cloned(),
        video_fallback_urls: stream
            .map(|stream| stream.urls.iter().skip(1).cloned().collect())
            .unwrap_or_default(),
        author: nonempty(state.pointer("/user/name")),
        avatar_url: avatar(&state),
        published_at: number(state.get("createTimeMillis"))
            .and_then(|millis| i64::try_from(millis / 1000).ok())
            .filter(|seconds| *seconds > 0),
        is_video: true,
        video_duration_seconds: number(video.get("durationMillis"))
            .or_else(|| number(selected.get("durationMillis")))
            .map(|millis| millis.div_ceil(1000)),
        video_quality: stream
            .and_then(|stream| stream.height)
            .map(|height| format!("{height}P")),
        source_url: target.source_url(),
        platform: Platform::AcFun,
        raw: state.clone(),
        ..Default::default()
    };
    Ok(AcFunContent {
        media,
        douga_id: target.douga_id.clone(),
        part: target.part,
        video_id: selected_id,
        cache_rendition: stream.and_then(|stream| stream.cache_rendition.clone()),
        author_id: id(state.pointer("/user/id")),
        views: number(state.get("viewCount")),
        likes: number(state.get("likeCount")),
        comments: number(state.get("commentCountRealValue"))
            .or_else(|| number(state.get("commentCount"))),
        favorites: number(state.get("stowCount")),
        shares: number(state.get("shareCount")),
        danmaku: number(state.get("danmakuCount")),
    })
}
