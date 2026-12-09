use super::*;
use serde_json::json;

fn source() -> Url {
    Url::parse("https://www.kurobbs.com/mc/post/123?enter_source=2").unwrap()
}
fn post() -> Value {
    json!({"id":"123","postTitle":"帖子标题","userName":"作者",
        "postContent":[{"contentType":1,"content":"第一段","children":[{"type":1,"content":"第一段"}]},
            {"contentType":2,"url":"https://prod-alicdn-community.kurobbs.com/first.png"},
            {"contentType":1,"content":"第二段"},
            {"contentType":2,"url":"https://prod-alicdn-community.kurobbs.com/second.png"}],
        "coverImages":[{"url":"https://prod-alicdn-community.kurobbs.com/preview.png"}],
        "headCodeUrl":"https://prod-alicdn-community.kurobbs.com/avatar.png","createTimestamp":1700000000123_i64})
}

#[test]
fn post_links_accept_game_prefix_and_query_but_require_an_entire_numeric_id() {
    assert_eq!(post_id(&source()).as_deref(), Some("123"));
    assert_eq!(
        post_id(&Url::parse("https://www.kurobbs.com/postDetail?postId=123").unwrap()).as_deref(),
        Some("123")
    );
    for path in ["/home", "/mc/post/123evil", "/topic/123", "/post/"] {
        assert!(post_id(&Url::parse(&format!("https://www.kurobbs.com{path}")).unwrap()).is_none());
    }
}

#[test]
fn structured_content_keeps_originals_in_order_without_duplicate_child_text_or_preview() {
    let mut detail = post();
    detail["postContent"]
        .as_array_mut()
        .unwrap()
        .push(json!({"contentType":3,"url":"https://example.com/not-an-image"}));
    let media = map_post(&detail, "123", &source()).unwrap();
    assert_eq!(media.title.as_deref(), Some("帖子标题"));
    assert_eq!(media.description.as_deref(), Some("第一段\n第二段"));
    assert_eq!(
        media.images,
        [
            "https://prod-alicdn-community.kurobbs.com/first.png",
            "https://prod-alicdn-community.kurobbs.com/second.png"
        ]
    );
    assert_eq!(
        media.avatar_url.as_deref(),
        Some("https://prod-alicdn-community.kurobbs.com/avatar.png")
    );
    assert_eq!(media.published_at, Some(1700000000));
    // A decorative cover must not become an extra original in gallery delivery.
    let card = media.card();
    assert!(card.metadata().gallery);
    assert_eq!(card.image_urls().count(), 2);
}

#[test]
fn old_quill_and_html_content_remain_readable() {
    let quill = json!([{"insert":"正文\n"},{"insert":{"image":"https://cdn.example/image.png"}},{"url":"https://cdn.example/image.png"}]);
    let (text, images) = rich_content(&Value::String(quill.to_string()));
    assert_eq!(text, "正文");
    assert_eq!(images, ["https://cdn.example/image.png"]);
    let (text, images) = rich_content(&json!("<p>HTML 正文</p>"));
    assert_eq!(text.trim(), "HTML 正文");
    assert!(images.is_empty());
}

#[test]
fn missing_or_other_post_and_hidden_content_are_errors() {
    assert!(map_post(&Value::Null, "123", &source()).is_err());
    for (key, value) in [
        ("id", json!("456")),
        ("postTitle", json!("")),
        ("isDown", json!(true)),
        ("isHide", json!(true)),
    ] {
        let mut value_post = post();
        value_post[key] = value;
        assert!(map_post(&value_post, "123", &source()).is_err());
    }
    let mut numeric = post();
    numeric["id"] = json!(123);
    assert!(map_post(&numeric, "123", &source()).is_ok());
}

#[test]
fn video_cover_uses_poster_and_hls_respects_duration_policy() {
    let mut value = post();
    value["videoId"] = json!("video-123");
    let mut media = map_post(&value, "123", &source()).unwrap();
    assert!(media.images.is_empty());
    assert!(media.card().metadata().poster.is_some());
    media.video_url = Some("https://cdn.example/video.m3u8?sign=preserved".into());
    media.video_duration_seconds = Some(38);
    let content = KurobbsContent {
        media,
        format: DownloadFormat::Hls {
            maximum_duration: 480,
        },
    };
    let candidate = content.download_candidate(60).unwrap();
    assert_eq!(
        candidate.format,
        DownloadFormat::Hls {
            maximum_duration: 60
        }
    );
    assert_eq!(
        candidate.url,
        "https://cdn.example/video.m3u8?sign=preserved"
    );
    assert!(content.download_candidate(30).is_none());
    assert_eq!(
        content.skip_reason(30),
        Some(SkipReason::DurationExceeded {
            duration: 38,
            maximum: 30
        })
    );
    assert_eq!(
        content.download_candidate(0).unwrap().format,
        DownloadFormat::Hls {
            maximum_duration: 0
        }
    );
}

#[test]
fn invalid_media_urls_cannot_become_downloads_or_gallery_images() {
    for url in [
        "http://127.0.0.1/private",
        "file:///etc/passwd",
        "https://user:secret@cdn.example/image.jpg",
    ] {
        assert!(media_url(&json!(url)).is_none());
    }
}

#[tokio::test]
async fn anonymous_h5_request_fetches_nested_post_and_rejects_business_errors() {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    let expected_post = post();
    let fixture = tokio::spawn(async move {
        let mut devices = Vec::new();
        for result in [
            json!({"code":200,"success":true,"data":{"postDetail":expected_post}}),
            json!({"code":102,"success":false,"data":null}),
        ] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            loop {
                let mut chunk = [0u8; 2048];
                let read = socket.read(&mut chunk).await.unwrap();
                assert!(read > 0);
                bytes.extend_from_slice(&chunk[..read]);
                if let Some(boundary) = bytes.windows(4).position(|value| value == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..boundary]);
                    let size: usize = headers
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|value| value.trim().parse().unwrap())
                        })
                        .unwrap();
                    if bytes.len() >= boundary + 4 + size {
                        break;
                    }
                }
            }
            let request = String::from_utf8(bytes).unwrap();
            let lower = request.to_ascii_lowercase();
            assert!(request.starts_with("POST http://api.kurobbs.com/forum/getPostDetail "));
            assert!(lower.contains("source: h5\r\n"));
            assert!(lower.contains("version: 2.5.1\r\n"));
            assert!(!lower.contains("\r\ncookie:"));
            assert!(request.contains("postId=123"));
            let device = lower
                .lines()
                .find_map(|line| line.strip_prefix("devcode: "))
                .unwrap()
                .to_owned();
            assert_eq!(device.len(), 32);
            devices.push(device);
            let body = result.to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
        assert_eq!(devices[0], devices[1]);
    });
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .proxy(reqwest::Proxy::http(proxy).unwrap())
        .build()
        .unwrap();
    let adapter = KurobbsAdapter::new(PageFetcher::new(client));
    let fields = [("postId", "123")];
    let response = adapter
        .api("http://api.kurobbs.com/forum/getPostDetail", &fields)
        .await
        .unwrap();
    let media = map_post(&response["data"]["postDetail"], "123", &source()).unwrap();
    assert_eq!(media.images.len(), 2);
    assert!(
        adapter
            .api("http://api.kurobbs.com/forum/getPostDetail", &fields)
            .await
            .is_err()
    );
    fixture.await.unwrap();
}
