use super::{FxResponse, TwitterAdapter, map_oembed, post_id};
use crate::{
    download::SkipReason,
    resolver::{CardImageKind, Platform, ResolvedContent},
};
use reqwest::Client;
use serde_json::json;
use url::Url;

#[test]
fn embed_keeps_post_text_without_footer_or_photo_link() {
    let source = Url::parse("https://x.com/alice/status/123").unwrap();
    let response = json!({
        "author_name": "Alice",
        "html": r#"<blockquote class="twitter-tweet"><p lang="ja">正文<br>引用 &amp; 标点 &mdash; 好き <a href="https://t.co/abc">pic.twitter.com/abc</a></p>&mdash; Alice (@alice) <a href="https://x.com/alice/status/123">November 5, 2026</a></blockquote>"#,
    });
    let post = map_oembed(&response, &source).unwrap();
    let card = post.card();

    assert_eq!(card.metadata().platform, Some(Platform::Twitter));
    assert_eq!(card.metadata().author.as_deref(), Some("Alice"));
    assert_eq!(card.body_text(), "正文\n引用 & 标点 — 好き");
    assert_eq!(post.filter_text(), "Alice\n正文\n引用 & 标点 — 好き");
    assert!(card.text().ends_with(source.as_str()));
    assert!(!card.is_gallery());
}

#[test]
fn supported_share_paths_use_the_same_post_id() {
    for source in [
        "https://x.com/_alice/status/123?s=20",
        "https://twitter.com/alice/status/123/photo/1",
        "https://x.com/i/web/status/123",
    ] {
        assert_eq!(
            post_id(&Url::parse(source).unwrap()),
            Some("123"),
            "{source}"
        );
    }
    for source in [
        "https://x.com/alice",
        "https://x.com/alice/status/invalid",
        "https://x.com/alice/status/123/unrelated",
    ] {
        assert_eq!(post_id(&Url::parse(source).unwrap()), None, "{source}");
    }
}

#[test]
fn legacy_oembed_endpoint_is_normalized_but_custom_endpoint_is_preserved() {
    for (input, expected) in [
        (
            "https://publish.twitter.com/oembed",
            "https://publish.x.com/oembed",
        ),
        ("https://example.com/oembed", "https://example.com/oembed"),
    ] {
        assert_eq!(
            TwitterAdapter::new(Client::new(), input.into()).endpoint,
            expected
        );
    }
}

#[tokio::test]
async fn endpoint_response_rejects_oversized_bodies_with_or_without_content_length() {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!(
        "http://{}/?token=fixture-secret",
        listener.local_addr().unwrap()
    );
    let oversized = " ".repeat(super::MAX_BODY_BYTES + 1);
    let responses = [
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}".to_owned(),
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            oversized.len()
        ),
        format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{oversized}\r\n0\r\n\r\n",
            oversized.len()
        ),
        "HTTP/1.1 302 Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}".to_owned(),
    ];
    let fixture = tokio::spawn(async move {
        for response in responses {
            let (mut socket, _) = listener.accept().await.unwrap();
            assert!(socket.read(&mut [0; 2048]).await.unwrap() > 0);
            // An oversized response may be rejected before the server finishes writing.
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .unwrap();
    for expected in [
        None,
        Some("size limit"),
        Some("size limit"),
        Some("HTTP 302"),
    ] {
        let response = client.get(&endpoint).send().await.unwrap();
        let result = super::read_json::<serde_json::Value>(response).await;
        if let Some(expected) = expected {
            let error = result.unwrap_err().to_string();
            assert!(error.contains(expected), "{error}");
            assert!(!error.contains("fixture-secret"), "{error}");
        } else {
            assert_eq!(result.unwrap(), json!({}));
        }
    }
    fixture.await.unwrap();
}

#[test]
fn fx_maps_trusted_original_photos_in_post_order_even_without_text() {
    let source = Url::parse("https://x.com/alice/status/123").unwrap();
    let response = serde_json::from_value::<FxResponse>(json!({
        "code": 200,
        "status": {
            "id": "123",
            "text": "",
            "author": {"name": "Alice", "avatar_url": "https://pbs.twimg.com/profile_images/avatar.jpg"},
            "created_timestamp": 1_793_844_087,
            "media": {"photos": [
                {"url": "https://pbs.twimg.com/media/b.jpg?name=orig"},
                {"url": "https://pbs.twimg.com.example.org/media/rejected.jpg"},
                {"url": "https://pbs.twimg.com/media/a.jpg?name=orig"}
            ]}
        }
    }))
    .unwrap();
    let post = response.into_post(&source, "123").unwrap();
    let card = post.card();

    assert!(card.is_gallery());
    assert_eq!(card.body_text(), "");
    assert_eq!(card.metadata().published_at, Some(1_793_844_087));
    assert_eq!(
        card.metadata().avatar_url.as_deref(),
        Some("https://pbs.twimg.com/profile_images/avatar.jpg")
    );
    assert_eq!(
        card.image_urls().collect::<Vec<_>>(),
        [
            "https://pbs.twimg.com/media/b.jpg?name=orig",
            "https://pbs.twimg.com/media/a.jpg?name=orig"
        ]
    );
}

#[test]
fn fx_rejects_wrong_post_id() {
    let source = Url::parse("https://x.com/alice/status/123").unwrap();
    let response = serde_json::from_value::<FxResponse>(json!({
        "code": 200,
        "status": {"id": "456", "text": "另一个帖子", "author": {"name": "Alice"}}
    }))
    .unwrap();
    assert!(response.into_post(&source, "123").is_err());
}

#[test]
fn fx_preserves_counts_for_text_and_gallery_without_inventing_missing_values() {
    let source = Url::parse("https://x.com/alice/status/123").unwrap();
    let response = serde_json::from_value::<FxResponse>(json!({
        "code": 200,
        "status": {
            "id": "123", "text": "正文", "author": {"name": "Alice"},
            "views": 6681, "replies": 0, "reposts": 36, "quotes": 6,
            "likes": 383, "bookmarks": null
        }
    }))
    .unwrap();
    let card = response.into_post(&source, "123").unwrap().card();
    let poster = card.metadata().poster.as_ref().unwrap();
    assert!(card.poster_cover_url().is_none());
    assert_eq!(poster.view_count, Some(6681));
    assert_eq!(poster.comment_count, Some(0));
    assert_eq!(poster.share_count, Some(42));
    assert_eq!(poster.favorite_count, None);

    let expected = "查看 6681 · 点赞 383 · 回复 0 · 转发 42";
    assert!(crate::delivery::gallery_text(&card).contains(expected));
    let message = serde_json::to_value(crate::delivery::card_message(&card)).unwrap();
    assert!(
        message[0]["data"]["text"]
            .as_str()
            .unwrap()
            .ends_with(expected)
    );
}

#[test]
fn fx_keeps_animations_in_gallery_order_and_out_of_the_video_queue() {
    let source = Url::parse("https://x.com/alice/status/123").unwrap();
    let response = serde_json::from_value::<FxResponse>(json!({
        "code": 200,
        "status": {
            "id": "123", "text": "", "author": {"name": "Alice"},
            "media": {"all": [
                {"type": "photo", "url": "https://pbs.twimg.com/media/first.jpg?name=orig"},
                {"type": "gif", "url": "https://video.twimg.com/tweet_video/animation.mp4"},
                {"type": "photo", "url": "https://pbs.twimg.com/media/last.jpg?name=orig"}
            ]}
        }
    }))
    .unwrap();
    let post = response.into_post(&source, "123").unwrap();
    let card = post.card();
    assert!(card.is_gallery());
    assert_eq!(
        card.gallery_images()
            .map(|image| (image.url.as_str(), image.kind))
            .collect::<Vec<_>>(),
        [
            (
                "https://pbs.twimg.com/media/first.jpg?name=orig",
                CardImageKind::Image
            ),
            (
                "https://video.twimg.com/tweet_video/animation.mp4",
                CardImageKind::Mp4Animation
            ),
            (
                "https://pbs.twimg.com/media/last.jpg?name=orig",
                CardImageKind::Image
            ),
        ]
    );
    assert!(post.download_candidate(0).is_none());
    assert!(post.skip_reason(0).is_none());
}

#[test]
fn fx_video_uses_only_cdn_mp4_variants_and_respects_duration_limit() {
    let source = Url::parse("https://x.com/alice/status/123").unwrap();
    let response = serde_json::from_value::<FxResponse>(json!({
        "code": 200,
        "status": {
            "id": "123", "text": "第一行\n正文", "author": {"name": "Alice"}, "views": 123,
            "media": {"videos": [{
                "type": "video",
                "url": "https://video.twimg.com/a.m3u8",
                "thumbnail_url": "https://pbs.twimg.com/cover.jpg",
                "duration": 35.05,
                "formats": [
                    {"url": "https://video.twimg.com/low.MP4", "bitrate": 1000},
                    {"url": "https://video.twimg.com/high.mp4", "bitrate": 2000},
                    {"url": "https://video.twimg.com.example.org/fake.mp4", "bitrate": 3000}
                ]
            }]}
        }
    }))
    .unwrap();
    let post = response.into_post(&source, "123").unwrap();
    let card = post.card();
    assert!(!card.is_gallery());
    assert_eq!(
        card.poster_cover_url(),
        Some("https://pbs.twimg.com/cover.jpg")
    );
    assert_eq!(card.body_text(), "第一行\n正文");
    let stats = card.metadata().poster.as_ref().unwrap();
    assert!(stats.title.is_empty());
    assert_eq!(stats.view_count, Some(123));
    assert_eq!(
        post.skip_reason(35),
        Some(SkipReason::DurationExceeded {
            duration: 36,
            maximum: 35
        })
    );
    let candidate = post.download_candidate(36).unwrap();
    assert_eq!(candidate.url, "https://video.twimg.com/high.mp4");
    assert_eq!(candidate.fallback_urls, ["https://video.twimg.com/low.MP4"]);
}

#[tokio::test]
#[ignore = "contacts FxTwitter and the X image CDN using an explicit public post URL"]
async fn public_fx_gallery_preview() -> anyhow::Result<()> {
    use std::sync::Arc;

    use crate::{config::ResolverConfig, resolver::ParserManager};
    use anyhow::{Context, ensure};
    use nuono_plugin::PluginTaskScope;

    let url = std::env::var("NUONO_TWITTER_LIVE_URL")?;
    let proxy = std::env::var("NUONO_TWITTER_LIVE_PROXY").unwrap_or_default();
    let parser = ParserManager::new(ResolverConfig {
        proxy: proxy.clone(),
        twitter_enabled: true,
        twitter_fx_enabled: true,
        ..ResolverConfig::default()
    })?;
    let matched = parser.match_url(&url).context("public X URL must match")?;
    let card = parser.resolve(&matched).await?.card();
    ensure!(
        card.is_gallery() && card.image_urls().next().is_some(),
        "public X post has no gallery"
    );
    let output = tempfile::tempdir()?;
    let tasks = Arc::new(PluginTaskScope::new("twitter-gallery-preview"));
    let result =
        crate::download::gallery::live_test::preview(card, &proxy, tasks.clone(), output.path())
            .await;
    tasks.shutdown().await;
    result
}

#[tokio::test]
#[ignore = "contacts FxTwitter and the X image CDN for a supplied public video post"]
async fn public_fx_statistics_preview() -> anyhow::Result<()> {
    use std::{path::PathBuf, sync::Arc};

    use anyhow::{Context, ensure};
    use nuono_plugin::PluginTaskScope;

    use crate::{config::ResolverConfig, render::CardRenderer, resolver::ParserManager};

    let url = std::env::var("NUONO_TWITTER_LIVE_URL")?;
    let output = PathBuf::from(std::env::var("NUONO_TWITTER_LIVE_POSTER_OUTPUT")?);
    let proxy = std::env::var("NUONO_TWITTER_LIVE_PROXY").unwrap_or_default();
    let parser = ParserManager::new(ResolverConfig {
        proxy: proxy.clone(),
        twitter_enabled: true,
        twitter_fx_enabled: true,
        ..ResolverConfig::default()
    })?;
    let matched = parser.match_url(&url).context("public X URL must match")?;
    let card = parser.resolve(&matched).await?.card();
    let poster = card.metadata().poster.as_ref().context("missing poster")?;
    ensure!(
        card.poster_cover_url().is_some()
            && [
                poster.view_count,
                poster.comment_count,
                poster.share_count,
                poster.like_count,
                poster.favorite_count,
            ]
            .into_iter()
            .all(|count| count.is_some()),
        "expected a poster with five counts"
    );
    let tasks = Arc::new(PluginTaskScope::new("twitter-statistics-preview"));
    let png = CardRenderer::new(&proxy, tasks.clone())?.render(card).await;
    tasks.shutdown().await;
    tokio::fs::write(output, png?).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "contacts FxTwitter and the X CDN using explicit public GIF and video URLs; requires FFmpeg"]
async fn public_fx_animation_and_video() -> anyhow::Result<()> {
    use std::io::Cursor;

    use crate::{
        config::ResolverConfig,
        download::{DownloadManager, images::ImageFetcher},
        resolver::ParserManager,
    };
    use anyhow::{Context, ensure};
    use image::{AnimationDecoder, ImageDecoder, codecs::gif::GifDecoder};

    let proxy = std::env::var("NUONO_TWITTER_LIVE_PROXY").unwrap_or_default();
    let parser = ParserManager::new(ResolverConfig {
        proxy: proxy.clone(),
        twitter_enabled: true,
        twitter_fx_enabled: true,
        ..ResolverConfig::default()
    })?;

    let gif_url = std::env::var("NUONO_TWITTER_LIVE_GIF_URL")?;
    let gif = parser
        .resolve(&parser.match_url(&gif_url).context("invalid GIF post URL")?)
        .await?;
    let card = gif.card();
    ensure!(
        card.is_gallery() && gif.download_candidate(0).is_none(),
        "GIF must take the image route"
    );
    let assets = ImageFetcher::new(&proxy)?.prepare_gallery(&card).await?;
    let segment = assets
        .values()
        .next()
        .context("gallery contains no GIF image")?;
    let wire = serde_json::to_value(segment)?;
    let source = wire["data"]["file"]
        .as_str()
        .context("missing GIF image bytes")?;
    let upload = nuono_plugin::media::resolve_image(
        source,
        &Client::new(),
        nuono_plugin::media::MAX_IMAGE_BYTES,
    )
    .await?;
    assert_eq!(upload.content_type, "image/gif");
    let decoder = GifDecoder::new(Cursor::new(&upload.bytes))?;
    let (width, height) = decoder.dimensions();
    let frames = decoder
        .into_frames()
        .try_fold(0usize, |count, frame| frame.map(|_| count + 1))?;
    ensure!(frames > 1, "GIF lost animation");
    println!(
        "GIF image segment: {width}x{height}, {frames} frames, {} bytes",
        upload.bytes.len()
    );

    let video_url = std::env::var("NUONO_TWITTER_LIVE_VIDEO_URL")?;
    let video = parser
        .resolve(
            &parser
                .match_url(&video_url)
                .context("invalid video post URL")?,
        )
        .await?;
    ensure!(
        video.card().poster_cover_url().is_some(),
        "video has no cover"
    );
    let candidate = video
        .download_candidate(480)
        .context("missing MP4 download candidate")?;
    let temp = tempfile::tempdir()?;
    let manager = DownloadManager::new(Some(&proxy), 1, 1, 49, temp.path().to_owned())?;
    let file = manager
        .try_reserve()
        .context("video queue is full")?
        .download(&candidate)
        .await?;
    let bytes = tokio::fs::read(&file.path).await?;
    ensure!(
        bytes.get(4..8) == Some(b"ftyp"),
        "video did not download as an MP4"
    );
    println!("MP4 video download: {} bytes", bytes.len());
    Ok(())
}
