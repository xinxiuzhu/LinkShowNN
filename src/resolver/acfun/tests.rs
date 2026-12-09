use serde_json::{Value, json};
use url::Url;

use super::state::{Target, parse};
use crate::{
    download::{DownloadFormat, SkipReason},
    resolver::{Platform, ResolvedContent},
};

fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../../tests/fixtures/acfun-video-info.json"
    ))
    .unwrap()
}

fn html(state: &Value) -> String {
    format!(
        "<script>window.pageInfo = window.videoInfo = {state}; window.videoResource = {{}};</script>"
    )
}

fn target(part: usize) -> Target {
    Target {
        douga_id: "46873583".into(),
        part,
    }
}

fn with_play(state: &mut Value, transform: impl FnOnce(&mut Value)) {
    let mut play: Value =
        serde_json::from_str(state["currentVideoInfo"]["ksPlayJson"].as_str().unwrap()).unwrap();
    transform(&mut play);
    state["currentVideoInfo"]["ksPlayJson"] = Value::String(play.to_string());
}

#[test]
fn public_page_produces_poster_with_real_avatar_and_actual_selected_quality() {
    let state = fixture();
    let content = parse(&html(&state), &target(1), 720).unwrap();
    let card = content.card();
    let metadata = card.metadata();
    assert_eq!(metadata.platform, Some(Platform::AcFun));
    assert_eq!(metadata.author.as_deref(), Some("yys大人"));
    assert_eq!(
        metadata.avatar_url.as_deref(),
        Some("https://imgs.aixifan.com/fixture-avatar-small.png?signature=avatar%2Bvalue")
    );
    assert_eq!(
        metadata.published_at,
        Some(state["createTimeMillis"].as_u64().unwrap() as i64 / 1000)
    );
    assert!(!card.is_gallery());
    assert_eq!(
        card.image_urls().collect::<Vec<_>>(),
        [state["coverUrl"].as_str().unwrap()]
    );
    let poster = metadata.poster.as_ref().unwrap();
    assert_eq!(poster.title, "《鸣潮》共鸣者「菲比」角色PV | 光的方向");
    assert_eq!(poster.content_id.as_deref(), Some("ac46873583"));
    assert_eq!(poster.author_id.as_deref(), Some("25692088"));
    assert_eq!(poster.video_quality.as_deref(), Some("720P"));
    assert_eq!(poster.view_count, Some(1038));
    assert_eq!(poster.like_count, Some(4));
    assert_eq!(poster.comment_count, Some(0));
    assert_eq!(poster.favorite_count, Some(0));
    assert!(poster.coin_count.is_none(), "AcFun 香蕉不能冒充 B 站投币");
    assert!(card.text().contains("清晰度：720P"));
    assert!(content.filter_text().contains("光的方向"));
    assert!(!content.filter_text().contains("<br>"));
    assert_eq!(content.media.video_duration_seconds, Some(276));
}

#[test]
fn hls_candidate_keeps_signed_main_and_backup_in_original_order() {
    let content = parse(&html(&fixture()), &target(1), 720).unwrap();
    let candidate = content.download_candidate(480).unwrap();
    assert_eq!(
        candidate.url,
        "https://tx-safety-video.acfun.cn/fixture-720p.m3u8?pkey=fixture%2Bmain&quality=720p"
    );
    assert_eq!(
        candidate.fallback_urls,
        ["https://ali-safety-video.acfun.cn/fixture-720p.m3u8?pkey=fixture%2Bbackup&quality=720p"]
    );
    assert_eq!(candidate.filename, "acfun_ac46873583.mp4");
    assert!(candidate.equivalent_fallbacks);
    assert_eq!(candidate.referer, "https://www.acfun.cn/");
    assert_eq!(
        candidate.format,
        DownloadFormat::Hls {
            maximum_duration: 480
        }
    );
    assert_eq!(
        content.download_candidate(0).unwrap().format,
        DownloadFormat::Hls {
            maximum_duration: 0
        }
    );
}

#[test]
fn quality_fallback_selects_real_lower_height_and_never_fabricates_mp4() {
    for (requested, expected) in [
        (1080, 1080),
        (720, 720),
        (600, 540),
        (540, 540),
        (480, 360),
        (360, 360),
        (240, 360),
        (2160, 1080),
    ] {
        let content = parse(&html(&fixture()), &target(1), requested).unwrap();
        assert_eq!(content.media.video_quality, Some(format!("{expected}P")));
        assert!(
            content
                .download_candidate(480)
                .unwrap()
                .url
                .contains(&format!("-{expected}p.m3u8?"))
        );
    }
}

#[test]
fn broken_primary_uses_first_valid_same_quality_backup_without_reordering_it() {
    let mut state = fixture();
    with_play(&mut state, |play| {
        let rep = &mut play["adaptationSet"][0]["representation"][1];
        rep["url"] = json!("http://127.0.0.1/private.m3u8");
        rep["backupUrl"] = json!([
            "https://ali-safety-video.acfun.cn/first.m3u8?pkey=A%2BB",
            "https://ali-safety-video.acfun.cn/first.m3u8?pkey=A%2BB",
            "https://tx-safety-video.acfun.cn/second.m3u8?pkey=C%2FD",
        ]);
    });
    let candidate = parse(&html(&state), &target(1), 720)
        .unwrap()
        .download_candidate(480)
        .unwrap();
    assert_eq!(
        candidate.url,
        "https://ali-safety-video.acfun.cn/first.m3u8?pkey=A%2BB"
    );
    assert!(candidate.equivalent_fallbacks);
    assert_eq!(
        candidate.fallback_urls,
        ["https://tx-safety-video.acfun.cn/second.m3u8?pkey=C%2FD"]
    );
}

#[test]
fn known_quality_is_preferred_over_unknown_and_equal_quality_preserves_page_order() {
    let mut state = fixture();
    with_play(&mut state, |play| {
        let reps = play["adaptationSet"][0]["representation"]
            .as_array_mut()
            .unwrap();
        let mut unknown = reps[0].clone();
        unknown.as_object_mut().unwrap().remove("height");
        unknown.as_object_mut().unwrap().remove("qualityType");
        unknown.as_object_mut().unwrap().remove("qualityLabel");
        unknown["url"] = json!("https://tx-safety-video.acfun.cn/unknown.m3u8");
        let mut repeated = reps[1].clone();
        repeated["url"] = json!("https://tx-safety-video.acfun.cn/repeated-720.m3u8");
        reps.insert(0, unknown);
        reps.push(repeated);
    });
    let content = parse(&html(&state), &target(1), 720).unwrap();
    assert_eq!(content.media.video_quality.as_deref(), Some("720P"));
    assert!(content.media.video_url.unwrap().contains("fixture-720p"));
}

#[test]
fn unknown_height_is_not_mislabeled_as_requested_quality() {
    let mut state = fixture();
    with_play(&mut state, |play| {
        play["adaptationSet"][0]["representation"] =
            json!([{"url":"https://tx-safety-video.acfun.cn/unknown.m3u8"}]);
    });
    let content = parse(&html(&state), &target(1), 1080).unwrap();
    assert!(content.media.video_quality.is_none());
    assert!(content.download_candidate(480).is_some());
    assert!(!content.card().text().contains("1080P"));
}

#[test]
fn duration_limit_is_applied_to_current_part_and_retains_card() {
    let content = parse(&html(&fixture()), &target(1), 720).unwrap();
    assert!(content.download_candidate(275).is_none());
    assert_eq!(
        content.skip_reason(275),
        Some(SkipReason::DurationExceeded {
            duration: 276,
            maximum: 275
        })
    );
    assert!(content.download_candidate(276).is_some());
    assert!(content.download_candidate(0).is_some());
    assert!(content.card().metadata().poster.is_some());
}

#[test]
fn absent_or_malformed_playback_keeps_video_card_and_explicit_skip() {
    for playback in [
        Value::Null,
        json!("not JSON"),
        json!({}),
        json!({"adaptationSet":[{"representation":[{"url":"http://192.168.1.1/private.m3u8"},{"url":"https://tx-safety-video.acfun.cn/not-a-hls.mp4"}]}]}),
    ] {
        let mut state = fixture();
        state["currentVideoInfo"]["ksPlayJson"] = playback;
        let content = parse(&html(&state), &target(1), 720).unwrap();
        assert!(content.download_candidate(480).is_none());
        assert_eq!(content.skip_reason(480), Some(SkipReason::NoPlayableStream));
        assert!(content.card().metadata().poster.is_some());
    }
}

#[test]
fn direct_object_playback_and_quality_labels_are_supported() {
    let mut state = fixture();
    state["currentVideoInfo"]["ksPlayJson"] = json!({"adaptationSet":[{"representation":[{
        "qualityLabel":"540P", "url":"https://tx-safety-video.acfun.cn/main.m3u8?pkey=untouched%3D"
    }]}]});
    let content = parse(&html(&state), &target(1), 720).unwrap();
    assert_eq!(content.media.video_quality.as_deref(), Some("540P"));
    assert_eq!(
        content.media.video_url.as_deref(),
        Some("https://tx-safety-video.acfun.cn/main.m3u8?pkey=untouched%3D")
    );
}

#[test]
fn avatar_frame_is_never_used_as_author_avatar_and_formal_head_url_is_fallback() {
    let mut state = fixture();
    state["user"]
        .as_object_mut()
        .unwrap()
        .remove("userHeadImgInfo");
    assert_eq!(
        parse(&html(&state), &target(1), 720)
            .unwrap()
            .media
            .avatar_url
            .as_deref(),
        Some("https://imgs.aixifan.com/fixture-avatar.png")
    );
    state["user"].as_object_mut().unwrap().remove("headUrl");
    assert!(
        parse(&html(&state), &target(1), 720)
            .unwrap()
            .media
            .avatar_url
            .is_none()
    );
}

#[test]
fn multiparts_bind_the_current_video_to_the_requested_part() {
    let mut state = fixture();
    state["videoList"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"999888", "title":"第二集", "durationMillis":123000}));
    assert!(parse(&html(&state), &target(2), 720).is_err());
    state["currentVideoId"] = json!(999888);
    state["currentVideoInfo"]["id"] = json!("999888");
    state["currentVideoInfo"]["durationMillis"] = json!(123000);
    let content = parse(&html(&state), &target(2), 720).unwrap();
    assert_eq!(content.media.video_duration_seconds, Some(123));
    assert!(
        content
            .card()
            .metadata()
            .poster
            .as_ref()
            .unwrap()
            .title
            .contains("分P2: 第二集")
    );
    assert_eq!(
        content.media.source_url,
        "https://www.acfun.cn/v/ac46873583_2"
    );
    assert_eq!(
        content.download_candidate(480).unwrap().filename,
        "acfun_ac46873583_p2.mp4"
    );
    assert!(parse(&html(&state), &target(1), 720).is_err());
    assert!(parse(&html(&state), &target(3), 720).is_err());
}

#[test]
fn unrelated_or_mismatched_state_does_not_parse_as_requested_video() {
    for change in [
        json!({"dougaId":"123"}),
        json!({"currentVideoId":123}),
        json!({"videoList":[]}),
        json!({"currentVideoInfo":{"id":"123"}}),
    ] {
        let mut state = fixture();
        state
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        assert!(parse(&html(&state), &target(1), 720).is_err());
    }
    for html in [
        "<title>AcFun 登录</title>",
        "<script>window.videoInfo = null;</script>",
        "<script>window.videoInfo = ({title:'not JSON'});</script>",
    ] {
        assert!(parse(html, &target(1), 720).is_err());
    }
}

#[test]
fn script_suffix_and_escaped_js_like_caption_remain_plain_data() {
    let mut state = fixture();
    state["description"] =
        json!("文字 } ; window.alert(\"never execute\"); <script>ignored</script>");
    let content = parse(
        &format!(
            "{}<script>throw new Error('do not run');</script>",
            html(&state)
        ),
        &target(1),
        720,
    )
    .unwrap();
    assert!(content.filter_text().contains("never execute"));
}

#[test]
fn video_target_requires_platform_host_numeric_ac_id_and_positive_part() {
    assert_eq!(
        Target::parse(&Url::parse("https://www.acfun.cn/v/ac46873583?share=1").unwrap()).unwrap(),
        target(1)
    );
    assert_eq!(
        Target::parse(&Url::parse("https://www.acfun.cn/v/ac46873583_2/").unwrap()).unwrap(),
        target(2)
    );
    for url in [
        "https://www.acfun.cn/",
        "https://www.acfun.cn/a/ac46873583",
        "https://www.acfun.cn/v/ac",
        "https://www.acfun.cn/v/ac0",
        "https://www.acfun.cn/v/ac46873583_0",
        "https://www.acfun.cn/v/ac46873583_two",
        "https://evil-acfun.cn/v/ac46873583",
        "https://www.acfun.cn/v/ac46873583/suffix",
    ] {
        assert!(Target::parse(&Url::parse(url).unwrap()).is_err(), "{url}");
    }
}

async fn local_page(response: String) -> (super::AcFunAdapter, tokio::task::JoinHandle<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let mut part = [0; 1024];
            let count = stream.read(&mut part).await.unwrap();
            assert!(count > 0);
            request.extend_from_slice(&part[..count]);
            assert!(request.len() < 8192);
        }
        stream.write_all(response.as_bytes()).await.unwrap();
        stream.shutdown().await.unwrap();
        String::from_utf8(request).unwrap()
    });
    let client = reqwest::Client::builder()
        .no_proxy()
        .proxy(reqwest::Proxy::all(proxy).unwrap())
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap();
    (
        super::AcFunAdapter::new(crate::resolver::fetch::PageFetcher::new(client), "720P"),
        server,
    )
}

#[tokio::test]
async fn real_fetcher_uses_anonymous_desktop_request_and_passes_hls_to_resolved_contract() {
    use crate::resolver::adapter::PlatformAdapter;
    let body = html(&fixture());
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let (adapter, server) = local_page(response).await;
    let resolved = adapter
        .resolve(&Url::parse("http://www.acfun.cn/v/ac46873583?share=fixture").unwrap())
        .await
        .unwrap();
    let request = server.await.unwrap().to_ascii_lowercase();
    assert!(request.starts_with("get http://www.acfun.cn/v/ac46873583?share=fixture http/1.1"));
    assert!(request.contains("user-agent: mozilla/5.0 (windows"));
    assert!(!request.contains("\r\ncookie:"));
    assert_eq!(
        resolved
            .card()
            .metadata()
            .poster
            .as_ref()
            .unwrap()
            .video_quality
            .as_deref(),
        Some("720P")
    );
    assert_eq!(
        resolved.download_candidate(480).unwrap().format,
        DownloadFormat::Hls {
            maximum_duration: 480
        }
    );
}

#[tokio::test]
async fn fetcher_rejects_off_platform_redirect_before_it_can_send_another_request() {
    use crate::resolver::adapter::PlatformAdapter;
    let response = "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1/private\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    let (adapter, server) = local_page(response.to_owned()).await;
    let error = adapter
        .resolve(&Url::parse("http://www.acfun.cn/v/ac46873583").unwrap())
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("hostname does not belong to acfun")
    );
    assert!(server.await.unwrap().contains("/v/ac46873583"));
}

#[test]
fn cache_identity_ignores_signed_cdn_addresses_but_tracks_selected_actual_rendition() {
    let identity = |state: &Value, requested| {
        parse(&html(state), &target(1), requested)
            .unwrap()
            .download_candidate(480)
            .unwrap()
            .cache_identity
    };
    let state = fixture();
    let baseline = identity(&state, 720);
    assert!(baseline.is_some());
    // 请求 800P 和 720P 实际都选择 720P，缓存应相同。
    assert_eq!(baseline, identity(&state, 800));
    assert_ne!(baseline, identity(&state, 1080));
    let mut refreshed = state.clone();
    with_play(&mut refreshed, |play| {
        let selected = &mut play["adaptationSet"][0]["representation"][1];
        selected["url"] = json!("https://ali-safety-video.acfun.cn/refreshed.m3u8?pkey=new");
        selected["backupUrl"] =
            json!(["https://tx-safety-video.acfun.cn/refreshed.m3u8?pkey=backup"]);
    });
    refreshed["title"] = json!("已编辑的标题");
    assert_eq!(baseline, identity(&refreshed, 720));
    for (field, replacement) in [
        ("id", json!(22)),
        ("codecs", json!("hevc")),
        ("width", json!(1200)),
        ("height", json!(700)),
        ("frameRate", json!(60)),
        ("avgBitrate", json!(1800)),
    ] {
        let mut changed = state.clone();
        with_play(&mut changed, |play| {
            play["adaptationSet"][0]["representation"][1][field] = replacement;
        });
        assert_ne!(baseline, identity(&changed, 720), "{field}");
    }
    let mut retranscoded = state;
    with_play(&mut retranscoded, |play| {
        play["videoId"] = json!("new-transcode-video")
    });
    assert_ne!(baseline, identity(&retranscoded, 720));
}

#[test]
fn cache_identity_binds_real_part_video_id_and_declines_unknown_representations() {
    let mut state = fixture();
    let first = parse(&html(&state), &target(1), 720)
        .unwrap()
        .download_candidate(480)
        .unwrap()
        .cache_identity;
    state["videoList"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"999888", "title":"第二P"}));
    state["currentVideoId"] = json!(999888);
    state["currentVideoInfo"]["id"] = json!(999888);
    let second = parse(&html(&state), &target(2), 720)
        .unwrap()
        .download_candidate(480)
        .unwrap()
        .cache_identity;
    assert!(second.is_some());
    assert_ne!(first, second);
    with_play(&mut state, |play| {
        play.as_object_mut().unwrap().remove("videoId");
    });
    let candidate = parse(&html(&state), &target(2), 720)
        .unwrap()
        .download_candidate(480)
        .unwrap();
    assert!(candidate.cache_identity.is_none());
    assert!(candidate.url.contains("720p.m3u8"));
}
