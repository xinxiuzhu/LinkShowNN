use std::{collections::HashMap, sync::Arc};

use nuono_canvas::{Image, ImageFormat, detect_format};
use nuono_plugin::{
    ImageOutputFormat, ImageOutputSettings, PluginTaskScope,
    image_output::{ImageOutputSettingsSource, PluginImageOutput},
};
use tokio::sync::RwLock;

use super::{compose_with_output, image::solid_png, renderer::CardRenderer};
use crate::resolver::{Card, CardPoster, Platform, card::CardMetadata};

struct LiveSettings(RwLock<ImageOutputSettings>);

#[nuono_plugin::async_trait]
impl ImageOutputSettingsSource for LiveSettings {
    async fn settings(&self) -> nuono_plugin::NuonoResult<ImageOutputSettings> {
        Ok(*self.0.read().await)
    }
}

#[tokio::test]
async fn same_renderer_reads_live_format_and_quality_for_each_generated_card() {
    let source = Arc::new(LiveSettings(RwLock::new(ImageOutputSettings::default())));
    let scope = Arc::new(
        PluginTaskScope::new("image-output-card")
            .with_image_output(PluginImageOutput::from_source(source.clone())),
    );
    let renderer = CardRenderer::new("", scope.clone()).unwrap();
    let card = Card::new()
        .line("生成图片质量测试 · Nuono 0123456789")
        .line("不同质量保留同一布局");
    let png = renderer.render(card.clone()).await.unwrap();
    assert_eq!(detect_format(&png), Some(ImageFormat::Png));
    let decoded_png = Image::decode(&png).unwrap();
    let dimensions = (decoded_png.width(), decoded_png.height());

    let mut sizes = Vec::new();
    for jpeg_quality in [20, 95] {
        *source.0.write().await = ImageOutputSettings {
            format: ImageOutputFormat::Jpeg,
            jpeg_quality,
        };
        let jpeg = renderer.render(card.clone()).await.unwrap();
        assert_eq!(detect_format(&jpeg), Some(ImageFormat::Jpeg));
        let decoded_jpeg = Image::decode(&jpeg).unwrap();
        assert_eq!((decoded_jpeg.width(), decoded_jpeg.height()), dimensions);
        sizes.push(jpeg.len());
    }
    assert!(
        sizes[1] > sizes[0],
        "quality must affect the production card encoder"
    );
    *source.0.write().await = ImageOutputSettings::default();
    assert_eq!(renderer.render(card).await.unwrap(), png);
    scope.shutdown().await;
}

#[test]
fn twitter_video_uses_the_poster_theme_with_or_without_counts() {
    let assets = HashMap::from([("cover".into(), solid_png(160, 90, [20, 80, 150]))]);
    let output = ImageOutputSettings::default();
    for poster in [
        None,
        Some(CardPoster {
            like_count: Some(42),
            ..Default::default()
        }),
    ] {
        let card = Card::new()
            .with_metadata(CardMetadata {
                platform: Some(Platform::Twitter),
                author: Some("作者".into()),
                video_cover_url: Some("cover".into()),
                poster,
                ..Default::default()
            })
            .line("帖子正文")
            .image("cover");
        let png = compose_with_output(&card, &assets, &output).unwrap();
        let image = Image::decode(&png).unwrap();
        assert_eq!(image.pixel(0, 0).unwrap().a, 0);
        assert!(
            image.pixel(20, 150).unwrap().r < 128,
            "expected a dark canvas"
        );
    }
}

#[test]
fn poster_png_keeps_transparent_corners_and_jpeg_uses_white_without_changing_layout() {
    let card = Card::new()
        .with_metadata(CardMetadata {
            video_cover_url: Some("cover".into()),
            poster: Some(CardPoster {
                title: "图片输出测试".into(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .image("cover");
    let assets = HashMap::from([("cover".into(), solid_png(160, 90, [20, 80, 150]))]);
    let png = compose_with_output(&card, &assets, &ImageOutputSettings::default()).unwrap();
    let png = Image::decode(&png).unwrap();
    assert_eq!(png.pixel(0, 0).unwrap().a, 0);
    let jpeg = compose_with_output(
        &card,
        &assets,
        &ImageOutputSettings {
            format: ImageOutputFormat::Jpeg,
            jpeg_quality: 90,
        },
    )
    .unwrap();
    assert_eq!(detect_format(&jpeg), Some(ImageFormat::Jpeg));
    let jpeg = Image::decode(&jpeg).unwrap();
    assert_eq!((jpeg.width(), jpeg.height()), (png.width(), png.height()));
    let corner = jpeg.pixel(0, 0).unwrap();
    assert!(corner.r >= 245 && corner.g >= 245 && corner.b >= 245);
}
