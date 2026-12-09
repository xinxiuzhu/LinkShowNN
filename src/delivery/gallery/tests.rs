use crate::resolver::card::{CardPublicDetails, CardStatsDisplay};
use crate::resolver::{CardComment, CardMetadata, CardPoster};

use super::*;

#[test]
fn global_comment_switch_hides_gallery_comments_and_retains_comment_count() {
    let card = Card::new().line("图集作品").with_metadata(CardMetadata {
        poster: Some(CardPoster {
            comment_count: Some(44),
            ..Default::default()
        }),
        comments: vec![CardComment {
            author: "评论者".into(),
            text: "这条评论不展示".into(),
            ..Default::default()
        }],
        ..Default::default()
    });
    assert!(gallery_text(&card).contains("评论者"));
    let hidden = gallery_text(&card.with_comments_visible(false));
    assert!(hidden.contains("评论 44"));
    assert!(!hidden.contains("评论者"));
    assert!(!hidden.contains("这条评论不展示"));
}

#[test]
fn gallery_text_shows_only_known_statistics_and_public_author_details() {
    let card = Card::new()
        .line("图集标题")
        .line("作品正文")
        .line("https://example.test/gallery")
        .with_metadata(CardMetadata {
            author: Some("测试作者".into()),
            published_at: Some(0),
            source_url: Some("https://example.test/gallery".into()),
            poster: Some(CardPoster {
                quality_notice: Some("未取得可用 1080P 源，本次获取 720P（未转码）".into()),
                like_count: Some(100),
                comment_count: Some(0),
                stats_display: CardStatsDisplay {
                    favorites: Some("2.3万".into()),
                    ..Default::default()
                },
                ..Default::default()
            }),
            public_details: CardPublicDetails {
                author_followers_display: Some("29.2万".into()),
                author_likes_display: Some("752.0万".into()),
                suggested_search: Some("动态背景图".into()),
            },
            ..Default::default()
        });
    let text = gallery_text(&card);
    assert!(text.contains("图集标题\n作品正文"));
    assert!(text.contains("作者：测试作者"));
    assert!(text.contains("1970-01-01 08:00:00"));
    assert!(text.contains("点赞 100 · 评论 0 · 收藏 2.3万"));
    assert!(!text.contains("分享"));
    assert!(text.contains("粉丝：29.2万"));
    assert!(text.contains("获赞：752.0万"));
    assert!(text.contains("大家都在搜：动态背景图"));
    assert!(!text.contains("https://example.test/gallery"));
    assert!(!text.contains("未取得可用"));
    assert!(!gallery_unavailable_text(&card).contains("未取得可用"));
}

#[test]
fn gallery_text_selects_highest_three_comments_without_extra_image_urls() {
    let card = Card::new().line("作品").with_metadata(CardMetadata {
        comments: vec![
            CardComment {
                author: "低赞评论".into(),
                text: "低赞正文".into(),
                like_count: 1,
                ..Default::default()
            },
            CardComment {
                author: "最高评论".into(),
                text: "最高正文[表情包]".into(),
                like_count: 99,
                pictures: vec!["https://cdn.example/attached.png".into()],
                avatar_url: Some("https://cdn.example/avatar.png".into()),
                ..Default::default()
            },
            CardComment {
                author: "第二评论".into(),
                text: "第二正文".into(),
                like_count: 9,
                ..Default::default()
            },
            CardComment {
                author: "第三评论".into(),
                text: "第三正文".into(),
                like_count: 8,
                like_count_display: Some("8".into()),
                ..Default::default()
            },
        ],
        ..Default::default()
    });
    let text = gallery_text(&card);
    assert!(!text.contains("低赞"));
    assert!(text.find("最高评论").unwrap() < text.find("第二评论").unwrap());
    assert!(text.find("第二评论").unwrap() < text.find("第三评论").unwrap());
    assert!(text.contains("最高正文[表情包] [含 1 张配图]"));
    assert!(!text.contains("https://cdn.example/"));
    assert!(!text.contains("可见评论"));
    assert!(!text.contains("点赞前三"));
}

#[test]
fn oversized_text_is_bounded_without_original_link() {
    let source = "https://example.test/gallery?complete=original";
    let card = Card::new()
        .line("汉".repeat(8000))
        .with_metadata(CardMetadata {
            source_url: Some(source.into()),
            comments: (0..3)
                .map(|index| CardComment {
                    author: format!("评论者{index}"),
                    text: "长".repeat(8000),
                    like_count: index,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        });
    let text = gallery_text(&card);
    assert!(text.chars().count() <= MAX_TEXT_CHARS);
    assert!(!text.contains(source));
    assert!(text.contains('…'));
    assert!(text.contains("评论者"));
}

#[test]
fn absent_optional_metadata_is_not_filled_with_fake_zeroes_or_times() {
    let card = Card::new().line("作品");
    assert_eq!(gallery_text(&card), "作品");
}

#[test]
fn long_text_cannot_hide_forward_limit_or_direct_fallback_notices() {
    for unsupported in [false, true] {
        let delivery = GalleryDelivery::new(
            "文".repeat(6000),
            (0..8)
                .map(|_| nuono_plugin::MessageSegment::image("base64://bounded-fixture"))
                .collect(),
            49,
        )
        .unwrap();
        let encoded = delivery.into_direct(unsupported).to_json();
        let text = encoded[0]["data"]["text"].as_str().unwrap();
        assert!(text.chars().count() <= MAX_TEXT_CHARS);
        assert!(text.contains("图集共 49 张"));
        assert!(text.contains("最多展示前 8 张"));
        assert_eq!(text.contains("当前平台不支持合并转发"), unsupported);
        assert!(!text.contains("原链接"));
        assert!(!text.contains("https://"));
    }
}

#[test]
fn all_platform_galleries_omit_source_and_share_urls_but_keep_authored_links() {
    use crate::resolver::Platform;
    for &platform in Platform::all() {
        let source = format!(
            "https://www.xiaohongshu.com/discovery/item/fixture?xsec_token={}",
            "signed".repeat(1000)
        );
        let original = "https://xhslink.cn/fixture";
        let card = Card::new()
            .line("图集标题")
            .line("正文里的参考网址 https://example.test/reference")
            .line(source.clone())
            .line(format!("  {original}  "))
            .with_metadata(CardMetadata {
                platform: Some(platform),
                gallery: true,
                source_url: Some(source.clone()),
                original_url: Some(original.into()),
                ..Default::default()
            });
        let text = gallery_text(&card);
        assert_eq!(
            text,
            "图集标题\n正文里的参考网址 https://example.test/reference"
        );
        assert!(!text.contains("xsec_token"));
        assert!(!text.contains(original));
        assert_eq!(
            card.metadata().source_url.as_deref(),
            Some(source.as_str()),
            "内部来源元数据仍可用于解析和下载"
        );
    }
}

#[test]
fn gallery_link_removal_keeps_other_cards_source_text() {
    let source = "https://example.test/video";
    let card = Card::new()
        .line("视频作品")
        .line(source)
        .with_metadata(CardMetadata {
            source_url: Some(source.into()),
            ..Default::default()
        });
    assert!(!card.is_gallery());
    assert!(card.text().contains(source));
    assert!(gallery_text(&card).contains("视频作品"));
}

#[test]
fn unavailable_gallery_notice_stays_visible_and_bounded_without_a_source_link() {
    let notice = "图集图片获取失败，本次仅发送作品信息。";
    let text = text_with_notice(&"文".repeat(8000), notice);
    assert!(text.chars().count() <= MAX_TEXT_CHARS);
    assert!(text.ends_with(notice));
    assert!(text.contains('…'));
    let source = "https://example.test/gallery";
    let card = Card::new().line(source).with_metadata(CardMetadata {
        gallery: true,
        source_url: Some(source.into()),
        ..Default::default()
    });
    assert_eq!(
        gallery_unavailable_text(&card),
        notice,
        "无文案回退也不得发送空消息"
    );
}

#[test]
fn image_only_gallery_does_not_leave_an_empty_text_message_or_forward_node() {
    let source = "https://example.test/gallery";
    let text = gallery_text(&Card::new().line(source).with_metadata(CardMetadata {
        gallery: true,
        source_url: Some(source.into()),
        ..Default::default()
    }));
    assert!(text.is_empty());
    let image = nuono_plugin::MessageSegment::image("base64://bounded-fixture");
    let direct = GalleryDelivery::new(text.clone(), vec![image.clone()], 1)
        .unwrap()
        .into_direct(false)
        .to_json();
    assert_eq!(direct.as_array().unwrap().len(), 1);
    assert_eq!(direct[0]["type"], "image");
    let nodes = GalleryDelivery::new(text, vec![image; 4], 4)
        .unwrap()
        .into_nodes("测试", "1");
    assert_eq!(nodes.len(), 4);
    assert!(
        nodes
            .iter()
            .all(|node| node["data"]["content"][0]["type"] == "image")
    );
}
