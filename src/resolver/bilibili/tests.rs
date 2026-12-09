use super::mapping::{
    apply_dash_and_durl, apply_live_anchor, bangumi_episode_title, map_favorite_info,
    map_live_info, map_video_page, map_video_view, needs_anonymous_html5, normalize_avatar_url,
    set_quality_notice, supplement_html5,
};
use bpi_rs::{fav::list::FavListDetailData, live::info::RoomInfoData};

use super::{
    model::{LiveInfo, VideoInfo, VideoViewPayload},
    streams::{DashStream, DurlStream, PlayUrl, Quality, choose_quality, stream_urls},
    urls::{Target, parse_url},
};
#[test]
fn extracts_targets_and_page() {
    assert!(matches!(
        parse_url("https://www.bilibili.com/video/BV1xx411c7mD?p=2")
            .unwrap()
            .unwrap()
            .target,
        Target::Video { page: 2, .. }
    ));
    assert!(matches!(
        parse_url("https://live.bilibili.com/123")
            .unwrap()
            .unwrap()
            .target,
        Target::Live { room_id: 123 }
    ));
    assert!(matches!(
        parse_url("https://www.bilibili.com/read/cv42")
            .unwrap()
            .unwrap()
            .target,
        Target::Article { id: 42 }
    ));
}
#[test]
fn chooses_quality_and_dedupes_backups() {
    let stream = DashStream {
        id: 64,
        base_url: "https://cdn/video.m4s".into(),
        backup_url: vec![
            "https://cdn/video.m4s".into(),
            "https://backup/video.m4s".into(),
        ],
        bandwidth: 1,
        ..Default::default()
    };
    assert_eq!(
        stream_urls(&stream),
        vec!["https://cdn/video.m4s", "https://backup/video.m4s"]
    );
    assert_eq!(choose_quality(&[stream], Quality::P1080).unwrap().id, 64);
}

#[test]
fn bilibili_avatar_thumbnails_are_bounded_and_idempotent() {
    for original in [
        "https://i1.hdslb.com/bfs/face/7e46de8313b89924565da6bd497f63e62224cf3f.jpg",
        "http://i2.hdslb.com/bfs/face/avatar.jpeg",
        "https://i1.hdslb.com/bfs/face/avatar.png",
        "https://i1.hdslb.com/bfs/face/avatar.webp",
        "https://i1.hdslb.com/bfs/face/avatar.gif",
        "https://cdn.images.hdslb.com/bfs/face/avatar.JPG",
    ] {
        let expected = format!("{original}@256w_256h_1c.webp");
        assert_eq!(normalize_avatar_url(original), expected);
        assert_eq!(normalize_avatar_url(&expected), expected);
        assert_eq!(
            normalize_avatar_url(&format!("{original}@4096w_4096h_1c.jpg")),
            expected
        );
    }
    assert_eq!(
        normalize_avatar_url("//i1.hdslb.com/bfs/face/avatar.jpg@96w_96h_1c.webp"),
        "https://i1.hdslb.com/bfs/face/avatar.jpg@256w_256h_1c.webp"
    );
}

#[test]
fn signed_or_unknown_avatar_sources_are_not_rewritten() {
    for source in [
        "https://i1.hdslb.com/bfs/face/avatar.jpg?token=AbC%2Bdef%2Fghi%3D&expires=123",
        "https://i1.hdslb.com/bfs/face/avatar.jpg@4096w_4096h_1c.jpg?token=signed",
        "https://i1.hdslb.com/bfs/face/avatar.jpg?",
        "https://i1.hdslb.com/bfs/face/avatar.jpg#original",
        "https://user:secret@i1.hdslb.com/bfs/face/avatar.jpg",
        "https://user@i1.hdslb.com/bfs/face/avatar.jpg",
        "ftp://i1.hdslb.com/bfs/face/avatar.jpg",
        "https://hdslb.com/bfs/face/avatar.jpg",
        "https://i1.hdslb.com.evil.test/bfs/face/avatar.jpg",
        "https://evilhdslb.com/bfs/face/avatar.jpg",
        "https://-cdn.hdslb.com/bfs/face/avatar.jpg",
        "https://cdn-.hdslb.com/bfs/face/avatar.jpg",
        "https://cdn..hdslb.com/bfs/face/avatar.jpg",
        "https://example.test/bfs/face/avatar.jpg",
        "https://i1.hdslb.com/bfs/archive/cover.jpg",
        "https://i1.hdslb.com/bfs/face/avatar.bin",
        "https://i1.hdslb.com/bfs/face/",
    ] {
        assert_eq!(normalize_avatar_url(source), source);
    }
}

#[test]
fn live_anchor_identity_is_bound_to_the_room_and_uses_a_small_avatar() {
    let mut info = LiveInfo {
        room_id: 1713423321,
        title: "真实房间标题".into(),
        cover_url: Some("https://i0.hdslb.com/bfs/live/new_room_cover/original.jpg".into()),
        anchor_mid: Some(387528955),
        live_status: 1,
        online: Some(991),
        ..Default::default()
    };
    let payload = serde_json::json!({"code": 0, "data": {"info": {
        "uid": 387528955, "uname": "贪玩の月饼",
        "face": "https://i1.hdslb.com/bfs/face/9d071ce2258bd3ae4332eac4d9febc08c841d5ca.jpg"
    }}});
    apply_live_anchor(&mut info, &payload).unwrap();
    assert_eq!(info.anchor.as_deref(), Some("贪玩の月饼"));
    assert_eq!(
        info.avatar_url.as_deref(),
        Some(
            "https://i1.hdslb.com/bfs/face/9d071ce2258bd3ae4332eac4d9febc08c841d5ca.jpg@256w_256h_1c.webp"
        )
    );
    assert_eq!(
        info.cover_url.as_deref(),
        Some("https://i0.hdslb.com/bfs/live/new_room_cover/original.jpg")
    );
    let mut mismatch = payload.clone();
    mismatch["data"]["info"]["uid"] = serde_json::json!(7);
    mismatch["data"]["info"]["uname"] = serde_json::json!("其他主播");
    assert!(apply_live_anchor(&mut info, &mismatch).is_err());
    assert_eq!(info.anchor.as_deref(), Some("贪玩の月饼"));
    let mut unavailable = payload;
    unavailable["code"] = serde_json::json!(-352);
    assert!(apply_live_anchor(&mut info, &unavailable).is_err());
    assert_eq!(info.room_id, 1713423321);
    assert_eq!(info.online, Some(991));
}

fn video_fixture() -> VideoViewPayload {
    serde_json::from_value(serde_json::json!({
        "aid": 42,
        "bvid": "BV1xx411c7mD",
        "videos": 1,
        "title": "视频",
        "pic": "//cdn/cover.jpg",
        "pubdate": 1_700_000_000,
        "owner": {"mid": 7, "name": "作者", "face": "//cdn/avatar.jpg"},
        "stat": {"aid": 42, "view": 10, "danmaku": 5, "reply": 6, "favorite": 4, "fav": null, "coin": 3, "share": 7, "like": 2},
        "cid": 101,
        "pages": [{"cid": 101, "page": 1, "part": "第一P", "duration": 30}]
    }))
    .unwrap()
}

#[test]
fn video_view_uses_a_cdn_thumbnail_only_for_the_author_avatar() {
    use super::content::VideoContent;
    use crate::resolver::ResolvedContent;

    let original = "https://i1.hdslb.com/bfs/face/7e46de8313b89924565da6bd497f63e62224cf3f.jpg";
    let expected = format!("{original}@256w_256h_1c.webp");
    let mut view = video_fixture();
    view.view.owner.face = original.into();
    view.view.pic = original.into();
    let info = map_video_view(&view, "作品正文".into(), Vec::new(), None).unwrap();
    assert_eq!(info.avatar_url.as_deref(), Some(expected.as_str()));
    assert_eq!(info.cover_url, original);
    assert_eq!(info.raw["owner"]["face"], original);
    let card = VideoContent(info).card();
    assert_eq!(
        card.metadata().avatar_url.as_deref(),
        Some(expected.as_str())
    );
    assert_eq!(card.metadata().video_cover_url.as_deref(), Some(original));
    assert_eq!(card.image_urls().collect::<Vec<_>>(), [original]);
    assert!(card.text().contains("作品正文"));
}

#[test]
fn video_cover_comes_from_pic_even_when_selected_page_has_another_first_frame() {
    use super::content::VideoContent;
    use crate::resolver::ResolvedContent;

    let view = video_fixture();
    let mut selected = map_video_page(&view.view.pages[0]);
    selected.first_frame = Some("https://cdn/first-frame.jpg".into());
    let info =
        map_video_view(&view, "简介".into(), vec![selected.clone()], Some(selected)).unwrap();
    assert_eq!(info.cover_url, "https://cdn/cover.jpg");
    assert_eq!(info.avatar_url.as_deref(), Some("https://cdn/avatar.jpg"));
    assert_eq!(info.published_at, Some(1_700_000_000));
    assert_eq!(info.raw["pubdate"], 1_700_000_000);
    let card = VideoContent(info).card();
    assert_eq!(
        card.image_urls().collect::<Vec<_>>(),
        ["https://cdn/cover.jpg"]
    );
    assert_eq!(
        card.metadata().video_cover_url.as_deref(),
        Some("https://cdn/cover.jpg")
    );
    assert_eq!(card.metadata().published_at, Some(1_700_000_000));
    let poster = card.metadata().poster.as_ref().unwrap();
    assert_eq!(poster.content_id.as_deref(), Some("BV1xx411c7mD"));
    assert_eq!(poster.author_id.as_deref(), Some("7"));
    assert_eq!(poster.view_count, Some(10));
    assert_eq!(poster.danmaku_count, Some(5));
    assert_eq!(poster.comment_count, Some(6));
    assert_eq!(poster.like_count, Some(2));
    assert_eq!(poster.coin_count, Some(3));
    assert_eq!(poster.favorite_count, Some(4));
    assert_eq!(poster.share_count, Some(7));
}

#[test]
fn absent_or_nonpositive_pubdate_stays_unknown() {
    for pubdate in [
        None,
        Some(serde_json::json!(null)),
        Some(serde_json::json!(0)),
        Some(serde_json::json!(-1)),
    ] {
        let mut raw = serde_json::to_value(video_fixture()).unwrap();
        match pubdate {
            Some(value) => raw["pubdate"] = value,
            None => {
                raw.as_object_mut().unwrap().remove("pubdate");
            }
        }
        let view: VideoViewPayload = serde_json::from_value(raw).unwrap();
        let info = map_video_view(&view, String::new(), Vec::new(), None).unwrap();
        assert!(info.published_at.is_none());
    }
}

fn play_url_fixture(dash: bool) -> PlayUrl {
    let value = if dash {
        serde_json::json!({
            "quality": 64,
            "dash": {
                "video": [{
                    "id": 64,
                    "baseUrl": "https://cdn/video.m4s",
                    "backupUrl": ["https://cdn/video.m4s", "https://backup/video.m4s"],
                    "bandwidth": 100
                }],
                "audio": [{
                    "id": 30280,
                    "baseUrl": "https://cdn/audio.m4s",
                    "backupUrl": [],
                    "bandwidth": 50
                }],
                "flac": {"display": true, "audio": null},
                "dolby": {"type": 0, "audio": null}
            }
        })
    } else {
        serde_json::json!({
            "quality": 32,
            "durl": [{
                "url": "https://cdn/video.mp4",
                "backup_url": ["https://cdn/video.mp4", "https://backup/video.mp4"]
            }]
        })
    };
    serde_json::from_value(value).unwrap()
}

fn apply_play_url(info: &mut VideoInfo, play: &PlayUrl, quality: Quality) {
    let _ = apply_dash_and_durl(
        info,
        play.dash_videos(),
        play.dash_audios(),
        play.progressive(),
        quality,
    );
}

fn complete_html5_fixture(quality: u64) -> PlayUrl {
    serde_json::from_value(serde_json::json!({
        "quality": quality,
        "timelength": 30_000,
        "durl": [{
            "url": "https://cdn/html5.mp4",
            "backup_url": ["https://cdn/html5.mp4", "https://backup/html5.mp4"],
            "length": 30_000
        }]
    }))
    .unwrap()
}

#[test]
fn selected_dash_quality_comes_from_the_track_not_the_top_level_claim() {
    let mut play = play_url_fixture(true);
    play.quality = Some(64);
    play.dash.as_mut().unwrap().video[0].id = 32;
    let mut info = VideoInfo::default();
    apply_play_url(&mut info, &play, Quality::P720);
    assert!(info.is_dash);
    assert_eq!(info.video_quality.as_deref(), Some("480P"));
    set_quality_notice(&mut info, true, true, Quality::P720);
    assert_eq!(
        info.quality_notice.as_deref(),
        Some("未登录，本次可获取480P；可登录后再尝试更高画质")
    );
}

#[test]
fn choosing_dash_never_exceeds_the_configured_maximum_or_selects_unknown_quality() {
    let streams = [
        DashStream {
            id: 80,
            bandwidth: 1000,
            base_url: "https://cdn/1080.m4s".into(),
            ..Default::default()
        },
        DashStream {
            id: 999,
            bandwidth: 9999,
            base_url: "https://cdn/unknown.m4s".into(),
            ..Default::default()
        },
    ];
    assert!(choose_quality(&streams, Quality::P720).is_none());
    assert_eq!(choose_quality(&streams, Quality::P1080).unwrap().id, 80);
    let only_720_60 = [DashStream {
        id: 74,
        base_url: "https://cdn/720-60.m4s".into(),
        ..Default::default()
    }];
    assert!(choose_quality(&only_720_60, Quality::P720).is_none());
    let mut sub_1080 = only_720_60.to_vec();
    sub_1080.push(DashStream {
        id: 32,
        base_url: "https://cdn/480.m4s".into(),
        ..Default::default()
    });
    assert_eq!(choose_quality(&sub_1080, Quality::P1080).unwrap().id, 74);
    let mut play = complete_html5_fixture(80);
    let mut info = VideoInfo::default();
    apply_play_url(&mut info, &play, Quality::P720);
    assert!(info.video_urls.is_empty());
    play.quality = Some(32);
    apply_play_url(&mut info, &play, Quality::P480);
    assert_eq!(info.video_quality.as_deref(), Some("480P"));
}

#[test]
fn anonymous_html5_is_only_requested_for_a_missing_target_or_unusable_primary() {
    assert!(needs_anonymous_html5(true, Quality::P720, true, Some(32)));
    assert!(needs_anonymous_html5(true, Quality::P1080, true, Some(64)));
    assert!(needs_anonymous_html5(true, Quality::P360, false, None));
    assert!(!needs_anonymous_html5(true, Quality::P720, true, Some(64)));
    assert!(!needs_anonymous_html5(true, Quality::P480, true, Some(16)));
    assert!(!needs_anonymous_html5(
        false,
        Quality::P1080,
        true,
        Some(32)
    ));
    assert!(needs_anonymous_html5(false, Quality::P1080, false, None));
}

#[test]
fn complete_higher_html5_replaces_lower_dash_and_transfers_real_quality_to_poster() {
    use super::content::VideoContent;
    use crate::resolver::ResolvedContent;

    let mut dash = play_url_fixture(true);
    dash.dash.as_mut().unwrap().video[0].id = 32;
    let mut info = VideoInfo {
        cover_url: "https://cdn/cover.jpg".into(),
        ..Default::default()
    };
    apply_play_url(&mut info, &dash, Quality::P720);
    assert_eq!(
        supplement_html5(
            &mut info,
            &complete_html5_fixture(64),
            Quality::P720,
            Some(32)
        ),
        Some(64)
    );
    assert!(!info.is_dash);
    assert!(info.audio_urls.is_empty());
    assert_eq!(
        info.video_urls,
        ["https://cdn/html5.mp4", "https://backup/html5.mp4"]
    );
    set_quality_notice(&mut info, true, true, Quality::P720);
    let card = VideoContent(info).card();
    let poster = card.metadata().poster.as_ref().unwrap();
    assert_eq!(poster.video_quality.as_deref(), Some("720P"));
    assert_eq!(
        poster.quality_notice.as_deref(),
        Some("未登录，本次可获取720P")
    );
}

#[test]
fn equal_lower_over_limit_or_incomplete_html5_preserves_complete_dash() {
    let mut incomplete = complete_html5_fixture(80);
    incomplete.durl.as_mut().unwrap()[0].length = Some(10_000);
    let mut segmented = complete_html5_fixture(80);
    segmented.durl.as_mut().unwrap().push(DurlStream {
        url: "https://cdn/part2.mp4".into(),
        ..Default::default()
    });
    let mut preview = complete_html5_fixture(80);
    preview.is_preview = true;
    let mut no_length = complete_html5_fixture(80);
    no_length.durl.as_mut().unwrap()[0].length = None;
    let mut unsafe_source = complete_html5_fixture(80);
    unsafe_source.durl.as_mut().unwrap()[0].url = "http://127.0.0.1/private.mp4".into();
    unsafe_source.durl.as_mut().unwrap()[0].backup_url.clear();
    for (play, wanted) in [
        (complete_html5_fixture(32), Quality::P1080),
        (complete_html5_fixture(64), Quality::P1080),
        (complete_html5_fixture(80), Quality::P720),
        (PlayUrl::default(), Quality::P1080),
        (incomplete, Quality::P1080),
        (segmented, Quality::P1080),
        (preview, Quality::P1080),
        (no_length, Quality::P1080),
        (unsafe_source, Quality::P1080),
    ] {
        let mut info = VideoInfo::default();
        apply_play_url(&mut info, &play_url_fixture(true), Quality::P1080);
        let before = (info.video_urls.clone(), info.audio_urls.clone());
        assert_eq!(
            supplement_html5(&mut info, &play, wanted, Some(64)),
            Some(64)
        );
        assert!(info.is_dash);
        assert_eq!((info.video_urls, info.audio_urls), before);
        assert_eq!(info.video_quality.as_deref(), Some("720P"));
    }
}

#[test]
fn html5_can_recover_an_unusable_primary_and_anonymous_notice_is_current_response_only() {
    let mut info = VideoInfo::default();
    assert_eq!(
        supplement_html5(&mut info, &complete_html5_fixture(32), Quality::P720, None),
        Some(32)
    );
    set_quality_notice(&mut info, true, true, Quality::P720);
    assert_eq!(
        info.quality_notice.as_deref(),
        Some("未登录，本次可获取480P；可登录后再尝试更高画质")
    );
    set_quality_notice(&mut info, false, false, Quality::P720);
    assert!(info.quality_notice.is_none());
    let _ = supplement_html5(
        &mut info,
        &complete_html5_fixture(64),
        Quality::P1080,
        Some(32),
    );
    set_quality_notice(&mut info, true, true, Quality::P1080);
    assert_eq!(
        info.quality_notice.as_deref(),
        Some("未登录，本次可获取720P；可登录后再尝试更高画质")
    );
    let mut no_stream = VideoInfo::default();
    set_quality_notice(&mut no_stream, true, true, Quality::P720);
    assert!(no_stream.quality_notice.is_none());
}

#[test]
fn configured_login_using_anonymous_recovery_only_reports_the_source_switch() {
    let mut info = VideoInfo::default();
    assert_eq!(
        supplement_html5(&mut info, &complete_html5_fixture(64), Quality::P1080, None),
        Some(64)
    );
    for wanted in [Quality::P720, Quality::P1080] {
        set_quality_notice(&mut info, false, true, wanted);
        assert_eq!(info.video_quality.as_deref(), Some("720P"));
        assert_eq!(info.quality_notice.as_deref(), Some("本次使用匿名播放源"));
        let notice = info.quality_notice.as_deref().unwrap();
        assert!(!notice.contains("未登录"));
        assert!(!notice.contains("可登录"));
    }
    set_quality_notice(&mut info, false, false, Quality::P1080);
    assert!(info.quality_notice.is_none());
}

#[test]
fn progressive_completeness_and_preview_flags_are_decoded_without_assuming_first_segment_is_full() {
    for flag in [serde_json::json!(1), serde_json::json!(true)] {
        let mut raw = serde_json::to_value(complete_html5_fixture(64)).unwrap();
        raw["is_preview"] = flag;
        let play: PlayUrl = serde_json::from_value(raw).unwrap();
        assert!(play.progressive().is_none());
    }
    let mut segmented = complete_html5_fixture(64);
    segmented.durl.as_mut().unwrap().push(DurlStream::default());
    assert!(segmented.progressive().is_none());
}

#[test]
fn video_info_without_quality_fields_remains_compatible_with_saved_payloads() {
    let info: VideoInfo = serde_json::from_value(serde_json::json!({})).unwrap();
    assert!(info.video_quality.is_none());
    assert!(info.quality_notice.is_none());
}

#[test]
fn bangumi_displays_selected_dash_id_and_actual_progressive_quality() {
    use super::mapping::apply_bangumi_play_url;
    use bpi_rs::bangumi::videostream_url::BangumiVideoStreamData;

    let track = |id, url| {
        serde_json::json!({
            "id": id, "base_url": url, "backup_url": [], "bandwidth": 100,
            "mime_type": "video/mp4", "codecs": "avc1", "width": 854, "height": 480,
            "frame_rate": "30", "sar": "1:1", "start_with_sap": 1,
            "segment_base": {"initialization": "0-1", "index_range": "2-3"},
            "codecid": 7, "size": 100, "md5": null
        })
    };
    let mut raw = serde_json::json!({
        "quality": 64, "accept_quality": [64, 32], "accept_format": "flv720,flv480",
        "accept_description": ["720P", "480P"], "format": "flv720", "video_codecid": 7,
        "has_paid": false, "support_formats": [], "code": 0, "fnver": 0,
        "video_project": true, "type": "DASH", "bp": 0, "vip_type": null,
        "vip_status": null, "is_drm": false, "no_rexcode": 0, "record_info": null,
        "dash": {
            "duration": 30, "min_buffer_time": 1.5,
            "video": [track(32, "https://cdn/bangumi-video.m4s")],
            "audio": [track(30280, "https://cdn/bangumi-audio.m4s")],
            "dolby": null, "flac": null
        }
    });
    let play: BangumiVideoStreamData = serde_json::from_value(raw.clone()).unwrap();
    let mut info = VideoInfo::default();
    apply_bangumi_play_url(&mut info, &play, Quality::P720);
    assert!(info.is_dash);
    assert_eq!(info.video_quality.as_deref(), Some("480P"));

    raw["dash"] = serde_json::Value::Null;
    raw["quality"] = serde_json::json!(32);
    raw["durl"] = serde_json::json!([{
        "size": 100, "ahead": "", "length": 30_000, "vhead": "", "backup_url": [],
        "url": "https://cdn/bangumi.mp4", "order": 1
    }]);
    let play: BangumiVideoStreamData = serde_json::from_value(raw).unwrap();
    apply_bangumi_play_url(&mut info, &play, Quality::P720);
    assert!(!info.is_dash);
    assert_eq!(info.video_quality.as_deref(), Some("480P"));
    assert_eq!(info.video_urls, ["https://cdn/bangumi.mp4"]);
}

/// 上游对无 Hi-Res 音轨的视频返回 `flac: {"display": true, "audio": null}`，
/// 且 `flac.audio` 是单对象而 `dolby.audio` 是数组。
#[test]
fn decodes_null_lossless_audio_and_falls_back_across_audio_tracks() {
    assert!(
        play_url_fixture(true)
            .dash
            .unwrap()
            .flac
            .unwrap()
            .audio
            .is_none()
    );

    let dolby: PlayUrl = serde_json::from_value(serde_json::json!({
        "dash": {
            "video": [{"id": 64, "baseUrl": "https://cdn/video.m4s"}],
            "audio": null,
            "dolby": {"type": 1, "audio": [{"id": 30250, "baseUrl": "https://cdn/dolby.m4s"}]}
        }
    }))
    .unwrap();
    assert_eq!(dolby.dash_audios().len(), 1);
    assert_eq!(dolby.dash_audios()[0].base_url, "https://cdn/dolby.m4s");

    let lossless: PlayUrl = serde_json::from_value(serde_json::json!({
        "dash": {
            "video": [{"id": 64, "baseUrl": "https://cdn/video.m4s"}],
            "flac": {"display": true, "audio": {"id": 30251, "baseUrl": "https://cdn/flac.m4s"}}
        }
    }))
    .unwrap();
    assert_eq!(lossless.dash_audios()[0].base_url, "https://cdn/flac.m4s");
}

/// 上游在同一个对象里同时下发 camelCase 与 snake_case 同义键。
#[test]
fn decodes_streams_carrying_duplicate_synonym_url_keys() {
    let stream: DashStream = serde_json::from_value(serde_json::json!({
        "id": 64,
        "baseUrl": "https://cdn/video.m4s",
        "base_url": "https://cdn/video.m4s",
        "backupUrl": ["https://backup-a/video.m4s"],
        "backup_url": ["https://backup-b/video.m4s"],
        "bandwidth": 100
    }))
    .unwrap();
    assert_eq!(stream.base_url, "https://cdn/video.m4s");
    assert_eq!(
        stream.backup_url,
        vec!["https://backup-a/video.m4s", "https://backup-b/video.m4s"]
    );
    assert_eq!(
        stream_urls(&stream),
        vec![
            "https://cdn/video.m4s",
            "https://backup-a/video.m4s",
            "https://backup-b/video.m4s"
        ]
    );
}

/// durl 目前只下发 `backup_url`，但同义键出现时也不应整体解析失败。
#[test]
fn decodes_durl_streams_with_either_backup_url_key() {
    let current: DurlStream = serde_json::from_value(serde_json::json!({
        "url": "https://cdn/video.mp4",
        "backup_url": ["https://backup-b/video.mp4"]
    }))
    .unwrap();
    assert_eq!(current.url, "https://cdn/video.mp4");
    assert_eq!(current.backup_url, vec!["https://backup-b/video.mp4"]);

    let both: DurlStream = serde_json::from_value(serde_json::json!({
        "url": "https://cdn/video.mp4",
        "backupUrl": ["https://backup-a/video.mp4"],
        "backup_url": ["https://backup-b/video.mp4"]
    }))
    .unwrap();
    assert_eq!(
        both.backup_url,
        vec!["https://backup-a/video.mp4", "https://backup-b/video.mp4"]
    );
}

#[test]
fn maps_video_stream_and_bangumi_fixtures_offline() {
    let view = video_fixture();
    let pages = view
        .view
        .pages
        .iter()
        .map(map_video_page)
        .collect::<Vec<_>>();
    let selected = pages.first().cloned();
    let mut info = map_video_view(&view, "简介".into(), pages, selected).unwrap();
    assert_eq!(info.duration, 30);
    assert_eq!(info.selected_page.as_ref().unwrap().part, "第一P");
    apply_play_url(&mut info, &play_url_fixture(true), Quality::P720);
    assert!(info.is_dash);
    assert_eq!(
        info.video_urls,
        vec!["https://cdn/video.m4s", "https://backup/video.m4s"]
    );
    assert_eq!(info.audio_urls, vec!["https://cdn/audio.m4s"]);

    let mut video_only = play_url_fixture(true);
    let video_only_dash = video_only.dash.as_mut().unwrap();
    video_only_dash.audio = None;
    video_only_dash.flac = None;
    video_only_dash.dolby = None;
    let mut video_only_info = map_video_view(
        &view,
        String::new(),
        view.view.pages.iter().map(map_video_page).collect(),
        Some(map_video_page(&view.view.pages[0])),
    )
    .unwrap();
    apply_play_url(&mut video_only_info, &video_only, Quality::P720);
    assert!(video_only_info.video_urls.is_empty());
    assert!(video_only_info.audio_urls.is_empty());
    assert!(!video_only_info.is_dash);
    assert_eq!(bangumi_episode_title("番剧", "第一话"), "番剧 - 第一话");
}

#[test]
fn falls_back_to_progressive_fixture_and_maps_favorite_live() {
    let view = video_fixture();
    let pages = view
        .view
        .pages
        .iter()
        .map(map_video_page)
        .collect::<Vec<_>>();
    let mut info =
        map_video_view(&view, String::new(), pages.clone(), pages.first().cloned()).unwrap();
    apply_play_url(&mut info, &play_url_fixture(false), Quality::P1080);
    assert!(!info.is_dash);
    assert!(info.audio_urls.is_empty());
    assert_eq!(
        info.video_urls,
        vec!["https://cdn/video.mp4", "https://backup/video.mp4"]
    );

    let favorite: FavListDetailData = serde_json::from_value(serde_json::json!({
        "info": {
            "id": 5, "fid": 5, "mid": 7, "attr": 0, "title": "收藏夹", "cover": "",
            "upper": {"mid": 7, "name": "收藏者", "face": "", "followed": null, "vip_type": null, "vip_status": null},
            "cover_type": 0, "cnt_info": {"collect": 0, "play": 0, "share": null, "thumb_up": null, "danmaku": null, "view_text_1": null},
            "type": 0, "intro": "", "ctime": 0, "mtime": 0, "state": 0, "fav_state": 1, "like_state": 0, "media_count": 1
        },
        "medias": [{
            "id": 42, "type": 2, "title": "收藏视频", "cover": "//cdn/fav.jpg", "intro": "收藏简介", "page": 1, "duration": 30,
            "upper": {"mid": 7, "name": "作者", "face": "", "followed": null, "vip_type": null, "vip_status": null},
            "attr": 0, "cnt_info": {"collect": 0, "play": 0, "share": null, "thumb_up": null, "danmaku": null, "view_text_1": null},
            "link": "", "ctime": 0, "pubtime": 0, "fav_time": 0, "bv_id": null, "bvid": "BV1xx411c7mD", "season": null
        }],
        "has_more": false, "ttl": 0
    })).unwrap();
    let mapped = map_favorite_info(&favorite);
    assert_eq!(mapped.total, 1);
    assert_eq!(mapped.items[0].aid, Some(42));
    assert_eq!(mapped.items[0].cover_url, "https://cdn/fav.jpg");
    assert_eq!(mapped.items[0].intro, "收藏简介");

    let room: RoomInfoData = serde_json::from_value(serde_json::json!({
        "uid": 7, "room_id": 123, "short_id": 0, "attention": 1, "online": 99,
        "is_portrait": false, "description": "", "live_status": 1, "area_id": 1,
        "parent_area_id": 1, "parent_area_name": "", "old_area_id": 0, "background": "",
        "title": "直播", "user_cover": "//cdn/live.jpg", "keyframe": "", "live_time": "",
        "tags": "", "room_silent_type": "", "room_silent_level": 0, "room_silent_second": 0,
        "area_name": "游戏", "hot_words": [], "hot_words_status": 0,
        "new_pendants": {"frame": {"name":"","value":"","position":0,"desc":"","area":0,"area_old":0,"bg_color":"","bg_pic":"","use_old_area":false}, "mobile_frame":null,"badge":null,"mobile_badge":null},
        "pk_status": 0, "pk_id": 0, "allow_change_area_time": 0, "allow_upload_cover_time": 0,
        "studio_info": null
    })).unwrap();
    let live = map_live_info(&room);
    assert_eq!(live.room_id, 123);
    assert_eq!(live.cover_url.as_deref(), Some("https://cdn/live.jpg"));
    assert_eq!(live.online, Some(99));
    assert_eq!(live.anchor_mid, Some(7));
    assert_eq!(live.area.as_deref(), Some("游戏"));
    assert!(live.parent_area.is_none());
    assert!(live.avatar_url.is_none());
}

fn cache_play_fixture() -> serde_json::Value {
    serde_json::json!({
        "quality": 80,
        "dash": {
            "video": [{
                "id": 64, "baseUrl": "https://cdn.bilivideo.com/video.m4s?deadline=1&sign=old",
                "backupUrl": ["https://backup.bilivideo.com/video.m4s?sign=backup"],
                "bandwidth": 900_000, "mimeType": "video/mp4", "codecs": "avc1.64001f",
                "codecid": 7, "width": 1280, "height": 720, "frameRate": "30"
            }],
            "audio": [{
                "id": 30280, "baseUrl": "https://cdn.bilivideo.com/audio.m4s?sign=old",
                "bandwidth": 192_000, "mimeType": "audio/mp4", "codecs": "mp4a.40.2"
            }]
        }
    })
}

fn cache_video_info(play: serde_json::Value, wanted: Quality) -> VideoInfo {
    let mut info = VideoInfo {
        aid: Some(170001),
        bvid: Some("BV17x411w7KC".into()),
        selected_page: Some(super::model::VideoPage {
            cid: Some(279786),
            page: 1,
            ..Default::default()
        }),
        ..Default::default()
    };
    super::mapping::apply_play_url(&mut info, &serde_json::from_value(play).unwrap(), wanted);
    info
}

#[test]
fn cache_identity_survives_cdn_signatures_and_bv_av_aliases_and_uses_actual_quality() {
    use crate::resolver::ResolvedContent;
    let original = cache_video_info(cache_play_fixture(), Quality::P720);
    let first = super::content::VideoContent(original.clone())
        .download_candidate(0)
        .unwrap();
    assert!(first.cache_identity.is_some());
    let mut refreshed = cache_play_fixture();
    refreshed["dash"]["video"][0]["baseUrl"] =
        serde_json::json!("https://another.bilivideo.com/video.m4s?deadline=999&sign=new");
    refreshed["dash"]["audio"][0]["baseUrl"] =
        serde_json::json!("https://another.bilivideo.com/audio.m4s?sign=new");
    let mut second_info = cache_video_info(refreshed, Quality::P1080);
    second_info.bvid = None;
    second_info.title = "标题编辑不改变视频".into();
    let second = super::content::VideoContent(second_info)
        .download_candidate(0)
        .unwrap();
    assert_ne!(first.url, second.url);
    assert_ne!(first.filename, second.filename);
    assert_eq!(first.cache_identity, second.cache_identity);
    for (aid, cid) in [(170002, 279786), (170001, 279787)] {
        let mut different = original.clone();
        different.aid = Some(aid);
        different.selected_page.as_mut().unwrap().cid = Some(cid);
        let candidate = super::content::VideoContent(different)
            .download_candidate(0)
            .unwrap();
        assert_ne!(first.cache_identity, candidate.cache_identity);
    }
}

#[test]
fn cache_identity_distinguishes_video_quality_codec_dimensions_and_audio_track() {
    use crate::resolver::ResolvedContent;
    let identity = |play| {
        super::content::VideoContent(cache_video_info(play, Quality::P1080))
            .download_candidate(0)
            .unwrap()
            .cache_identity
    };
    let baseline = identity(cache_play_fixture());
    for (path, replacement) in [
        ("/dash/video/0/id", serde_json::json!(80)),
        (
            "/dash/video/0/codecs",
            serde_json::json!("hev1.1.6.L120.90"),
        ),
        ("/dash/video/0/codecid", serde_json::json!(12)),
        ("/dash/video/0/width", serde_json::json!(1920)),
        ("/dash/video/0/frameRate", serde_json::json!("60")),
        ("/dash/audio/0/id", serde_json::json!(30232)),
        ("/dash/audio/0/codecs", serde_json::json!("ec-3")),
    ] {
        let mut changed = cache_play_fixture();
        *changed.pointer_mut(path).unwrap() = replacement;
        assert_ne!(baseline, identity(changed), "{path}");
    }
}

#[test]
fn cache_identity_separates_progressive_from_dash_and_requires_real_stream_specs() {
    use crate::resolver::ResolvedContent;
    let progressive = serde_json::json!({
        "quality": 64, "format": "mp4", "video_codecid": 7, "timelength": 30_000,
        "durl": [{"url": "https://cdn.bilivideo.com/video.mp4?sign=old",
            "length": 30_000, "size": 123_456}]
    });
    let identity = |play| {
        super::content::VideoContent(cache_video_info(play, Quality::P1080))
            .download_candidate(0)
            .unwrap()
            .cache_identity
    };
    let baseline = identity(progressive.clone());
    assert!(baseline.is_some());
    assert_ne!(baseline, identity(cache_play_fixture()));
    let mut refreshed = progressive.clone();
    refreshed["durl"][0]["url"] =
        serde_json::json!("https://other.bilivideo.com/video.mp4?sign=new");
    assert_eq!(baseline, identity(refreshed));
    let mut codec = progressive.clone();
    codec["video_codecid"] = serde_json::json!(12);
    assert_ne!(baseline, identity(codec));
    let mut unknown = progressive;
    unknown.as_object_mut().unwrap().remove("video_codecid");
    assert!(identity(unknown).is_none());
    let mut preview_dash = cache_play_fixture();
    preview_dash["is_preview"] = serde_json::json!(1);
    assert!(identity(preview_dash).is_none());
    let mut unknown_dash = cache_play_fixture();
    let video = unknown_dash["dash"]["video"][0].as_object_mut().unwrap();
    video.remove("codecs");
    video.remove("codecid");
    assert!(identity(unknown_dash).is_none());
}

#[test]
fn html5_upgrade_replaces_dash_cache_rendition() {
    let mut info = cache_video_info(cache_play_fixture(), Quality::P720);
    let dash = info.cache_rendition.clone();
    let html5: PlayUrl = serde_json::from_value(serde_json::json!({
        "quality": 80, "format": "mp4", "video_codecid": 7, "timelength": 30_000,
        "durl": [{"url": "https://cdn.bilivideo.com/html5.mp4?sign=fresh",
            "length": 30_000, "size": 234_567}]
    }))
    .unwrap();
    assert_eq!(
        supplement_html5(&mut info, &html5, Quality::P1080, Some(64)),
        Some(80)
    );
    assert!(!info.is_dash);
    assert_ne!(info.cache_rendition, dash);
    assert_eq!(info.cache_rendition, html5.progressive_cache_rendition());
}
