use super::*;
use serde_json::json;
fn payload() -> Value {
    json!({"VideoBase":{"VideoId":"video-123","Status":"Normal","Duration":"37.696"},"PlayInfoList":{"PlayInfo":[
        {"Encrypt":0,"StreamType":"video","Format":"m3u8","Definition":"LD","Width":540,"Height":960,"Bitrate":"800","Size":4000,"PlayURL":"https://cdn.example/low.m3u8"},
        {"Encrypt":0,"StreamType":"video","Format":"m3u8","Definition":"HD","Width":1080,"Height":1920,"Bitrate":"2600","Size":12000,"PlayURL":"https://cdn.example/high.m3u8?sign=old"}]}})
}
#[test]
fn vod_signature_matches_independent_hmac_sha1_vector() {
    let params = BTreeMap::from([
        ("Action".into(), "GetPlayInfo".into()),
        ("AuthInfo".into(), "a+b/==".into()),
        ("PlayConfig".into(), "{}".into()),
        ("VideoId".into(), "video-123".into()),
    ]);
    assert_eq!(
        signature(&params, "fixture-secret").unwrap(),
        "x1qhJvP8CASSRh5yS0+bIVfQN08="
    );
}
#[test]
fn selected_hls_identity_is_stable_across_signed_urls_and_tracks_actual_stream() {
    let original = select_stream(&payload(), "video-123", "post-123", None).unwrap();
    assert_eq!(original.url, "https://cdn.example/high.m3u8?sign=old");
    assert_eq!(original.duration, Some(38));
    assert_eq!(original.quality.as_deref(), Some("1080P"));
    assert!(matches!(original.format, DownloadFormat::Hls { .. }));
    let mut changed = payload();
    changed["PlayInfoList"]["PlayInfo"][1]["PlayURL"] =
        json!("https://cdn.example/high.m3u8?sign=new");
    assert_eq!(
        select_stream(&changed, "video-123", "post-123", None)
            .unwrap()
            .identity,
        original.identity
    );
    assert_ne!(
        select_stream(&changed, "video-123", "other-post", None)
            .unwrap()
            .identity,
        original.identity
    );
}
#[test]
fn mismatched_video_encrypted_audio_and_private_streams_are_rejected() {
    assert!(select_stream(&payload(), "other-video", "post-123", None).is_err());
    for (field, value) in [
        ("Encrypt", json!(1)),
        ("StreamType", json!("audio")),
        ("Format", json!("dash")),
        ("PlayURL", json!("http://127.0.0.1/private")),
    ] {
        let mut changed = payload();
        for stream in changed["PlayInfoList"]["PlayInfo"].as_array_mut().unwrap() {
            stream[field] = value.clone();
        }
        assert!(select_stream(&changed, "video-123", "post-123", None).is_err());
    }
}
#[test]
fn mp4_stream_needs_no_hls_conversion_and_secrets_never_enter_identity() {
    let mut changed = payload();
    changed["PlayInfoList"]["PlayInfo"][1]["Format"] = json!("mp4");
    let stream = select_stream(&changed, "video-123", "post-123", None).unwrap();
    assert_eq!(stream.format, DownloadFormat::Direct);
    assert!(!stream.identity.rendition.contains("sign="));
}

#[test]
fn configured_tiers_use_short_edge_and_fallback_without_mixing_cache_entries() {
    let source = payload();
    let highest = select_stream(&source, "video-123", "post-123", None).unwrap();
    let exact = select_stream(&source, "video-123", "post-123", Some(540)).unwrap();
    assert_eq!(exact.quality.as_deref(), Some("540P"));
    assert_ne!(exact.identity, highest.identity);
    for target in [360, 720] {
        let fallback = select_stream(&source, "video-123", "post-123", Some(target)).unwrap();
        assert_eq!(fallback.quality.as_deref(), Some("540P"));
        assert_eq!(fallback.identity, exact.identity);
    }

    let mut landscape = source.clone();
    landscape["PlayInfoList"]["PlayInfo"][0]["Width"] = json!(960);
    landscape["PlayInfoList"]["PlayInfo"][0]["Height"] = json!(540);
    assert_eq!(
        select_stream(&landscape, "video-123", "post-123", Some(720))
            .unwrap()
            .quality
            .as_deref(),
        Some("540P")
    );

    let mut with_exact_tier = source;
    let mut stream = with_exact_tier["PlayInfoList"]["PlayInfo"][0].clone();
    stream["Width"] = json!(720);
    stream["Height"] = json!(1280);
    stream["PlayURL"] = json!("https://cdn.example/720.m3u8");
    with_exact_tier["PlayInfoList"]["PlayInfo"]
        .as_array_mut()
        .unwrap()
        .push(stream);
    let exact = select_stream(&with_exact_tier, "video-123", "post-123", Some(720)).unwrap();
    assert_eq!(exact.url, "https://cdn.example/720.m3u8");
    assert_eq!(exact.quality.as_deref(), Some("720P"));
}

#[test]
fn requested_tier_never_invents_dimensions_for_unknown_streams() {
    let mut source = payload();
    source["PlayInfoList"]["PlayInfo"][1]["Width"] = Value::Null;
    source["PlayInfoList"]["PlayInfo"][1]["Height"] = Value::Null;
    assert_eq!(
        select_stream(&source, "video-123", "post-123", Some(720))
            .unwrap()
            .quality
            .as_deref(),
        Some("540P")
    );
    source["PlayInfoList"]["PlayInfo"][0]["Width"] = Value::Null;
    source["PlayInfoList"]["PlayInfo"][0]["Height"] = Value::Null;
    let unknown = select_stream(&source, "video-123", "post-123", Some(720)).unwrap();
    assert_eq!(unknown.quality, None);
    assert_eq!(unknown.url, "https://cdn.example/high.m3u8?sign=old");
}
