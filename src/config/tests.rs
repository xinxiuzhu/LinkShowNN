use std::path::Path;

use super::{ResolverConfig, default_config::resolver_options, model::sandbox_readable_dir};
use crate::resolver::Platform;
use serde_json::{Value, json};

#[test]
fn missing_values_use_declared_defaults_and_native_lists_still_decode() {
    let expected = ResolverConfig::defaults_json();
    for input in [Value::Null, json!({})] {
        assert_eq!(
            serde_json::to_value(ResolverConfig::load(input).unwrap()).unwrap(),
            expected
        );
    }
    let config = ResolverConfig::load(json!({
        "proxy": "http://127.0.0.1:8080",
        "blacklist_users": ["1001"],
        "blocked_keywords": "[\"关键词\"]",
        "future_setting": "preserved by host",
    }))
    .unwrap();
    assert_eq!(config.proxy, "http://127.0.0.1:8080");
    assert_eq!(config.blacklist_users, ["1001"]);
    assert_eq!(config.blocked_keywords, ["关键词"]);
    assert_eq!(config.live_poll_interval, expected["live_poll_interval"]);
}

#[test]
fn legacy_webpage_settings_do_not_block_loading_after_engine_removal() {
    let config = ResolverConfig::load(json!({
        "obscura_enabled": true,
        "obscura_timeout_seconds": 30,
        "obscura_settle_ms": 1000,
        "show_comments": false,
        "bili_quality": "480P",
    }))
    .unwrap();
    assert!(!config.show_comments);
    assert_eq!(config.bili_quality, "480P");
    let fields = ResolverConfig::get_schema();
    assert!(
        fields
            .iter()
            .all(|field| !field.key.starts_with("obscura_"))
    );
    let defaults = ResolverConfig::defaults_json();
    assert!(
        defaults
            .as_object()
            .unwrap()
            .keys()
            .all(|key| !key.starts_with("obscura_"))
    );
}

#[test]
fn twitter_photo_lookup_is_explicitly_enabled() {
    let defaults = ResolverConfig::load(json!({"twitter_enabled": true})).unwrap();
    assert_eq!(
        defaults.twitter_api_endpoint,
        "https://publish.x.com/oembed"
    );
    assert!(!defaults.twitter_fx_enabled);

    let enabled = ResolverConfig::load(json!({"twitter_fx_enabled": true})).unwrap();
    assert!(enabled.twitter_fx_enabled);
}

#[test]
fn music_uses_native_endpoints_by_default_and_keeps_optional_legacy_configuration() {
    assert!(ResolverConfig::default().ncm_api_host.is_empty());
    let config = ResolverConfig::load(json!({"ncm_api_host":"http://127.0.0.1:3000"})).unwrap();
    assert_eq!(config.ncm_api_host, "http://127.0.0.1:3000");
    assert!(
        resolver_options()
            .iter()
            .any(|option| option.value == "qqmusic")
    );
}

#[test]
fn comment_display_and_platform_quality_options_are_declared_in_default_config() {
    let old = ResolverConfig::load(json!({"bili_quality": "480P"})).unwrap();
    assert!(old.show_comments);
    assert_eq!(old.bili_quality, "480P");
    assert_eq!(old.douyin_quality, "1080P");
    assert_eq!(old.xhs_quality, "1080P");
    let configured = ResolverConfig::load(json!({
        "show_comments": false,
        "bili_quality": "720P",
        "douyin_quality": "480P",
        "xhs_quality": "360P",
    }))
    .unwrap();
    assert!(!configured.show_comments);
    assert_eq!(configured.douyin_quality, "480P");
    assert_eq!(configured.xhs_quality, "360P");
    let fields = ResolverConfig::get_schema();
    let comments = fields
        .iter()
        .find(|field| field.key == "show_comments")
        .unwrap();
    assert_eq!(comments.field_type, nuono_plugin::ConfigFieldType::Switch);
    for key in ["bili_quality", "douyin_quality", "xhs_quality"] {
        let field = fields.iter().find(|field| field.key == key).unwrap();
        assert_eq!(field.field_type, nuono_plugin::ConfigFieldType::Select);
        assert_eq!(
            field
                .options
                .as_ref()
                .unwrap()
                .iter()
                .map(|option| option.value.as_str())
                .collect::<Vec<_>>(),
            ["1080P", "720P", "480P", "360P"]
        );
    }
}

#[test]
fn explicit_invalid_values_do_not_fall_back_to_defaults() {
    for input in [
        json!(false),
        json!([]),
        json!("config"),
        json!({"render_cards": null}),
        json!({"concurrent_limit": null}),
        json!({"blacklist_users": "not a JSON array"}),
        json!({"blacklist_users": [1]}),
        json!({"media_transport": null}),
        json!({"media_transport": "remote"}),
    ] {
        assert!(ResolverConfig::load(input.clone()).is_err(), "{input}");
    }
}

#[test]
fn acfun_quality_and_disabled_platform_are_declared_without_changing_older_config() {
    assert_eq!(
        ResolverConfig::load(json!({"bili_quality": "480P"}))
            .unwrap()
            .acfun_quality,
        "720P"
    );
    assert_eq!(
        ResolverConfig::load(json!({"acfun_quality": "540P"}))
            .unwrap()
            .acfun_quality,
        "540P"
    );
    assert!(ResolverConfig::load(json!({"acfun_quality": "480P"})).is_err());
    let options = resolver_options();
    assert!(
        options
            .iter()
            .any(|option| option.value == "acfun" && option.label == "AcFun")
    );
    let fields = ResolverConfig::get_schema();
    let quality = fields
        .iter()
        .find(|field| field.key == "acfun_quality")
        .unwrap();
    assert_eq!(quality.field_type, nuono_plugin::ConfigFieldType::Select);
    assert_eq!(
        quality
            .options
            .as_ref()
            .unwrap()
            .iter()
            .map(|option| option.value.as_str())
            .collect::<Vec<_>>(),
        ["1080P", "720P", "540P", "360P"]
    );
}

#[test]
fn kurobbs_quality_preserves_highest_default_and_validates_declared_tiers() {
    assert_eq!(
        ResolverConfig::load(json!({})).unwrap().kurobbs_quality,
        "highest"
    );
    let field = ResolverConfig::get_schema()
        .into_iter()
        .find(|field| field.key == "kurobbs_quality")
        .unwrap();
    assert_eq!(field.field_type, nuono_plugin::ConfigFieldType::Select);
    assert_eq!(field.section.as_deref(), Some("库街区"));
    let options = field.options.unwrap();
    assert_eq!(options[0].label, "最高可用");
    assert_eq!(
        options
            .iter()
            .map(|option| option.value.as_str())
            .collect::<Vec<_>>(),
        ["highest", "1080P", "720P", "540P", "360P"]
    );
    for option in options {
        assert_eq!(
            ResolverConfig::load(json!({"kurobbs_quality": option.value}))
                .unwrap()
                .kurobbs_quality,
            option.value
        );
    }
    for invalid in [json!("480P"), json!("unknown"), json!(720), Value::Null] {
        assert!(ResolverConfig::load(json!({"kurobbs_quality": invalid})).is_err());
    }
}

#[test]
fn schema_defaults_round_trip_without_changing_array_storage() {
    let defaults = Value::Object(
        ResolverConfig::get_schema()
            .into_iter()
            .map(|field| (field.key, field.default))
            .collect(),
    );
    assert_eq!(
        defaults.as_object().unwrap().len(),
        ResolverConfig::defaults_json().as_object().unwrap().len()
    );
    for key in [
        "disabled_resolvers",
        "blacklist_users",
        "blacklist_groups",
        "blocked_keywords",
    ] {
        assert!(defaults[key].is_string());
    }
    let parsed = ResolverConfig::load(defaults).unwrap();
    assert_eq!(
        serde_json::to_value(parsed).unwrap(),
        ResolverConfig::defaults_json()
    );
}

#[test]
fn disabled_resolver_choices_follow_the_registered_platforms() {
    let options = resolver_options();
    assert_eq!(
        options
            .iter()
            .map(|option| option.value.as_str())
            .collect::<Vec<_>>(),
        Platform::all()
            .iter()
            .map(|platform| platform.as_str())
            .collect::<Vec<_>>(),
    );
    let field = ResolverConfig::get_schema()
        .into_iter()
        .find(|field| field.key == "disabled_resolvers")
        .unwrap();
    assert_eq!(field.ui.editor.as_deref(), Some("multiselect"));
    assert_eq!(field.ui.encoding.as_deref(), Some("json_string"));
    assert!(field.ui.allow_custom);
    assert_eq!(field.options.as_ref().unwrap().len(), options.len());
    let config = ResolverConfig::load(json!({
        "disabled_resolvers": serde_json::to_string(&options.iter().map(|option| &option.value).collect::<Vec<_>>()).unwrap(),
        "blacklist_users": "[\"1001\",\"1002\"]",
        "blacklist_groups": "[\"2001\"]",
        "blocked_keywords": "[\"中文关键词\",\"spoiler\"]",
    })).unwrap();
    let native_value = serde_json::to_value(config).unwrap();
    assert_eq!(native_value["blacklist_users"], json!(["1001", "1002"]));
    assert_eq!(
        native_value["blocked_keywords"],
        json!(["中文关键词", "spoiler"])
    );
    let reparsed = ResolverConfig::load(native_value.clone()).unwrap();
    assert_eq!(serde_json::to_value(reparsed).unwrap(), native_value);
}

#[test]
fn accepts_legacy_json_string_arrays() {
    let config = ResolverConfig::load(json!({
        "disabled_resolvers": "[\"twitter\"]",
        "blacklist_users": "[\"1001\"]",
        "blacklist_groups": "[]",
        "blocked_keywords": "[\"spoiler\"]"
    }))
    .unwrap();

    assert_eq!(config.disabled_resolvers, vec!["twitter"]);
    assert_eq!(config.blacklist_users, vec!["1001"]);
    assert_eq!(config.blacklist_groups, Vec::<String>::new());
    assert_eq!(config.blocked_keywords, vec!["spoiler"]);
}

#[test]
fn retains_legacy_resolver_names_without_rewriting_their_case() {
    let config = ResolverConfig::load(json!({
        "disabled_resolvers": "[\"Twitter\",\"future_platform\"]"
    }))
    .unwrap();
    assert_eq!(
        config.disabled_resolvers,
        vec!["Twitter", "future_platform"]
    );
}

#[test]
fn media_output_dir_defaults_to_empty_and_accepts_override() {
    assert_eq!(ResolverConfig::default().media_output_dir, "");

    let config = ResolverConfig::load(json!({
        "media_output_dir": "/tmp/linkshownn-media"
    }))
    .unwrap();

    assert_eq!(config.media_output_dir, "/tmp/linkshownn-media");
}

#[test]
fn cache_cleanup_defaults_apply_to_existing_config_and_zero_disables_it() {
    let old = ResolverConfig::load(json!({"enable_media_download": false})).unwrap();
    assert_eq!(old.cache_cleanup_hours, 24);
    for hours in [0, 1, 48, 168] {
        let config = ResolverConfig::load(json!({"cache_cleanup_hours": hours})).unwrap();
        assert_eq!(config.cache_cleanup_hours, hours);
    }
    for hours in [json!(-1), json!(169), Value::Null, json!(1.5)] {
        assert!(
            ResolverConfig::load(json!({"cache_cleanup_hours": hours})).is_err(),
            "{hours}"
        );
    }

    let field = ResolverConfig::get_schema()
        .into_iter()
        .find(|field| field.key == "cache_cleanup_hours")
        .unwrap();
    assert_eq!(field.default, json!(24));
    assert_eq!(field.section.as_deref(), Some("媒体下载"));
    assert_eq!(field.ui.unit.as_deref(), Some("小时"));
    assert!(field.ui.visible_when.is_none());
}

#[test]
fn cache_capacity_defaults_apply_to_existing_config_and_zero_disables_only_capacity() {
    let old = ResolverConfig::load(json!({"enable_media_download": false})).unwrap();
    assert_eq!(old.cache_max_mb, 2048);
    for limit in [0, 1, 2048, 1_048_576] {
        let config = ResolverConfig::load(json!({"cache_max_mb": limit})).unwrap();
        assert_eq!(config.cache_max_mb, limit);
        assert_eq!(config.cache_cleanup_hours, 24);
    }
    let without_expiry = ResolverConfig::load(json!({"cache_cleanup_hours": 0})).unwrap();
    assert_eq!(without_expiry.cache_max_mb, 2048);
    for limit in [
        json!(-1),
        json!(1_048_577),
        Value::Null,
        json!(1.5),
        json!("2048"),
        json!(true),
    ] {
        assert!(
            ResolverConfig::load(json!({"cache_max_mb": limit})).is_err(),
            "{limit}"
        );
    }

    let field = ResolverConfig::get_schema()
        .into_iter()
        .find(|field| field.key == "cache_max_mb")
        .unwrap();
    assert_eq!(field.default, json!(2048));
    assert_eq!(field.section.as_deref(), Some("媒体下载"));
    assert_eq!(field.min, Some(0));
    assert_eq!(field.max, Some(1_048_576));
    assert_eq!(field.ui.unit.as_deref(), Some("MB"));
    assert!(field.ui.visible_when.is_none());
}

#[test]
fn media_transport_defaults_to_content_and_allows_explicit_shared_paths() {
    let old = ResolverConfig::load(json!({
        "enable_media_download": true,
        "media_output_dir": "~/Downloads/LinkShowNN",
    }))
    .unwrap();
    assert_eq!(old.media_transport, "base64");
    assert_eq!(old.media_output_dir, "~/Downloads/LinkShowNN");
    for transport in ["local", "url"] {
        let config = ResolverConfig::load(json!({"media_transport": transport})).unwrap();
        assert_eq!(config.media_transport, transport);
    }

    let field = ResolverConfig::get_schema()
        .into_iter()
        .find(|field| field.key == "media_transport")
        .unwrap();
    assert_eq!(field.field_type, nuono_plugin::ConfigFieldType::Select);
    assert_eq!(field.section.as_deref(), Some("媒体下载"));
    assert_eq!(
        field
            .options
            .as_ref()
            .unwrap()
            .iter()
            .map(|option| option.value.as_str())
            .collect::<Vec<_>>(),
        ["base64", "url", "local"]
    );
    // The transport choice stays visible even while media download is off, so the
    // option is discoverable; the description states when it takes effect.
    assert!(field.ui.visible_when.is_none());
    assert!(field.description.contains("后台下载媒体"));
}

#[test]
fn configured_media_dir_wins_over_sandbox_fallback() {
    let config = ResolverConfig {
        media_output_dir: "  /srv/onebot/shared  ".into(),
        ..ResolverConfig::default()
    };
    assert_eq!(
        config.resolve_media_dir(Path::new("/plugin/data")),
        Path::new("/srv/onebot/shared")
    );
}

#[test]
fn empty_media_dir_avoids_plugin_data_dir_when_sandbox_dir_exists() {
    // 保存目录只沿用宿主的默认位置，不代表 OneBot 具有同一文件命名空间。
    let resolved = ResolverConfig::default().resolve_media_dir(Path::new("/plugin/data"));
    match sandbox_readable_dir() {
        Some(expected) => assert_eq!(resolved, expected),
        None => assert_eq!(resolved, Path::new("/plugin/data/media")),
    }
}

#[test]
fn scoped_override_metadata_covers_personal_and_group_preferences_only() {
    let fields = ResolverConfig::get_schema();
    let user_scoped: std::collections::BTreeSet<&str> = fields
        .iter()
        .filter(|field| field.user_scoped)
        .map(|field| field.key.as_str())
        .collect();
    let group_scoped: std::collections::BTreeSet<&str> = fields
        .iter()
        .filter(|field| field.group_scoped)
        .map(|field| field.key.as_str())
        .collect();

    assert_eq!(
        user_scoped,
        std::collections::BTreeSet::from([
            "acfun_quality",
            "bili_quality",
            "blocked_case_sensitive",
            "blocked_keywords",
            "disabled_resolvers",
            "douyin_quality",
            "enable_media_download",
            "enable_parse_miniapp",
            "kurobbs_quality",
            "render_cards",
            "show_comments",
            "video_duration_maximum",
            "xhs_quality",
        ])
    );
    assert_eq!(
        group_scoped,
        std::collections::BTreeSet::from([
            "acfun_quality",
            "bili_quality",
            "blacklist_users",
            "blocked_case_sensitive",
            "blocked_keywords",
            "disabled_resolvers",
            "douyin_quality",
            "enable_media_download",
            "enable_parse_miniapp",
            "kurobbs_quality",
            "render_cards",
            "show_comments",
            "user_cooldown",
            "video_duration_maximum",
            "xhs_quality",
        ])
    );

    // 凭据、代理、磁盘路径、并发容量与外部接口配置必须严格保持站点级独占。
    for site_only in [
        "proxy",
        "concurrent_limit",
        "media_transport",
        "media_output_dir",
        "cache_cleanup_hours",
        "cache_max_mb",
        "video_max_mb",
        "download_concurrent_limit",
        "download_queue_limit",
        "blacklist_groups",
        "bili_cookie",
        "douyin_cookie",
        "xhs_cookie",
        "live_enabled",
        "live_poll_interval",
        "live_max_subscriptions",
        "ncm_api_host",
        "twitter_enabled",
        "twitter_api_endpoint",
        "twitter_fx_enabled",
    ] {
        let field = fields
            .iter()
            .find(|field| field.key == site_only)
            .unwrap_or_else(|| panic!("缺少站点配置字段 {site_only}"));
        assert!(
            !field.user_scoped && !field.group_scoped,
            "站点级字段 {site_only} 不得声明个人或群级覆盖"
        );
    }
}
