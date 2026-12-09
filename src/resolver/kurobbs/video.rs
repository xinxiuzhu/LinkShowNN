//! Playback credentials are issued by the public post API for one video only.
//! Keep them in this request; neither credentials nor signed URLs enter raw metadata.

use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::Value;
use sha1::Sha1;
use url::Url;

use super::{KurobbsAdapter, media_url, read_json};
use crate::download::{DownloadFormat, model::CacheIdentity};

const PLAY_API: &str = "https://api.kurobbs.com/forum/video/refreshPlayCode";

pub(super) struct Stream {
    pub url: String,
    pub format: DownloadFormat,
    pub duration: Option<u64>,
    pub quality: Option<String>,
    pub identity: CacheIdentity,
}

pub(super) async fn resolve(
    adapter: &KurobbsAdapter,
    video_id: &str,
    post_id: &str,
) -> Result<Stream> {
    let playback = adapter.api(PLAY_API, &[("videoId", video_id)]).await?;
    let data = &playback["data"];
    ensure!(
        data["videoId"].as_str() == Some(video_id),
        "库街区播放授权对应其他视频"
    );
    let encoded = data["playAuth"]
        .as_str()
        .filter(|value| value.len() <= 128 * 1024)
        .context("库街区未返回有效播放授权")?;
    let decoded = STANDARD.decode(encoded).context("库街区播放授权编码无效")?;
    let auth: Value = serde_json::from_slice(&decoded).context("库街区播放授权格式无效")?;
    if let Some(id) = auth.pointer("/VideoMeta/VideoId").and_then(Value::as_str) {
        ensure!(id == video_id, "库街区播放授权对应其他视频");
    }
    let region = auth["Region"].as_str().context("库街区播放授权缺少区域")?;
    ensure!(
        !region.is_empty()
            && region.len() <= 32
            && region
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'),
        "库街区播放区域无效"
    );
    let mut params = BTreeMap::from([
        ("Action".into(), "GetPlayInfo".into()),
        ("AuthTimeout".into(), "7200".into()),
        ("Channel".into(), "HTML5".into()),
        ("Definition".into(), "FD,LD,SD,HD".into()),
        ("Format".into(), "JSON".into()),
        ("PlayConfig".into(), "{}".into()),
        ("PlayerVersion".into(), "2.29.2".into()),
        ("Rand".into(), uuid::Uuid::new_v4().to_string()),
        ("ReAuthInfo".into(), "{}".into()),
        ("SignatureMethod".into(), "HMAC-SHA1".into()),
        ("SignatureNonce".into(), uuid::Uuid::new_v4().to_string()),
        ("SignatureVersion".into(), "1.0".into()),
        ("StreamType".into(), "video".into()),
        ("Version".into(), "2017-03-21".into()),
        ("VideoId".into(), video_id.into()),
    ]);
    for key in ["AccessKeyId", "AuthInfo", "SecurityToken"] {
        params.insert(
            key.into(),
            auth[key]
                .as_str()
                .filter(|value| !value.is_empty())
                .context("库街区播放授权缺少必要字段")?
                .into(),
        );
    }
    let secret = auth["AccessKeySecret"]
        .as_str()
        .filter(|value| !value.is_empty())
        .context("库街区播放授权缺少签名字段")?;
    let signature = signature(&params, secret)?;
    params.insert("Signature".into(), signature);
    // The host is fixed to Aliyun VOD; a remote PlayDomain cannot redirect the
    // temporary grant to an arbitrary host. All errors strip the signed query.
    let url = Url::parse(&format!("https://vod.{region}.aliyuncs.com/"))?;
    let response = adapter
        .fetcher
        .client()
        .get(url)
        .query(&params)
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;
    select_stream(
        &read_json(response).await?,
        video_id,
        post_id,
        adapter.quality,
    )
}

fn encode(value: &str) -> String {
    let mut output = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~()*!'".contains(&byte) {
            output.push(char::from(byte));
        } else {
            use std::fmt::Write;
            write!(output, "%{byte:02X}").unwrap();
        }
    }
    output
}

fn signature(params: &BTreeMap<String, String>, secret: &str) -> Result<String> {
    let canonical = params
        .iter()
        .map(|(key, value)| format!("{}={}", encode(key), encode(value)))
        .collect::<Vec<_>>()
        .join("&");
    let mut hmac = Hmac::<Sha1>::new_from_slice(format!("{secret}&").as_bytes())
        .context("库街区播放签名初始化失败")?;
    hmac.update(format!("GET&%2F&{}", encode(&canonical)).as_bytes());
    Ok(STANDARD.encode(hmac.finalize().into_bytes()))
}

fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
}

fn short_edge(stream: &Value) -> u64 {
    stream["Width"]
        .as_u64()
        .unwrap_or(0)
        .min(stream["Height"].as_u64().unwrap_or(0))
}

fn select_stream(
    payload: &Value,
    video_id: &str,
    post_id: &str,
    target: Option<u64>,
) -> Result<Stream> {
    ensure!(
        payload
            .pointer("/VideoBase/VideoId")
            .and_then(Value::as_str)
            == Some(video_id),
        "库街区播放信息对应其他视频或已失效"
    );
    ensure!(
        payload
            .pointer("/VideoBase/Status")
            .and_then(Value::as_str)
            .is_none_or(|status| status == "Normal"),
        "库街区视频当前不可播放"
    );
    let streams: Vec<_> = payload
        .pointer("/PlayInfoList/PlayInfo")
        .and_then(Value::as_array)
        .context("库街区视频没有播放流")?
        .iter()
        .filter(|stream| {
            stream["Encrypt"].as_u64() == Some(0)
                && stream["StreamType"].as_str() == Some("video")
                && matches!(stream["Format"].as_str(), Some("mp4" | "m3u8"))
                && media_url(&stream["PlayURL"]).is_some()
        })
        .collect();
    // A portrait video's short edge defines its P label too. Prefer the nearest
    // lower tier; only step up to the minimum tier when no lower one is available.
    let selected_edge = target.and_then(|target| {
        let edges = || {
            streams
                .iter()
                .map(|stream| short_edge(stream))
                .filter(|edge| *edge > 0)
        };
        edges()
            .filter(|edge| *edge <= target)
            .max()
            .or_else(|| edges().min())
    });
    let stream = streams
        .into_iter()
        .filter(|stream| selected_edge.is_none_or(|edge| short_edge(stream) == edge))
        .max_by(|a, b| {
            let size = |value: &Value| {
                value["Width"]
                    .as_u64()
                    .unwrap_or(0)
                    .saturating_mul(value["Height"].as_u64().unwrap_or(0))
            };
            size(a)
                .cmp(&size(b))
                .then_with(|| {
                    number(&a["Bitrate"])
                        .unwrap_or(0.0)
                        .total_cmp(&number(&b["Bitrate"]).unwrap_or(0.0))
                })
                .then_with(|| (a["Format"] == "mp4").cmp(&(b["Format"] == "mp4")))
        })
        .context("库街区视频没有可用的未加密播放流")?;
    let format = if stream["Format"] == "m3u8" {
        DownloadFormat::Hls {
            maximum_duration: 480,
        }
    } else {
        DownloadFormat::Direct
    };
    let width = stream["Width"].as_u64().unwrap_or(0);
    let height = stream["Height"].as_u64().unwrap_or(0);
    let edge = width.min(height);
    let quality = (edge > 0).then(|| format!("{edge}P"));
    let duration = number(&stream["Duration"])
        .or_else(|| number(&payload["VideoBase"]["Duration"]))
        .filter(|duration| *duration < u64::MAX as f64)
        .map(|duration| duration.ceil() as u64);
    let play_url = media_url(&stream["PlayURL"]).context("库街区视频缺少有效播放地址")?;
    let stream_format = stream["Format"]
        .as_str()
        .context("库街区视频缺少流格式字段")?;
    Ok(Stream {
        url: play_url,
        format,
        duration,
        quality,
        identity: CacheIdentity {
            platform: "kurobbs".into(),
            media_id: post_id.into(),
            part: video_id.into(),
            rendition: format!(
                "vod:{}:{}:{width}x{height}:{}:{}",
                stream_format,
                stream["Definition"].as_str().unwrap_or_default(),
                stream["Bitrate"],
                stream["Size"]
            ),
        },
    })
}

#[cfg(test)]
#[path = "video/tests.rs"]
mod tests;
