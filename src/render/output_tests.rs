use std::{collections::HashMap, sync::Arc};

use ::image::{DynamicImage, GenericImageView, ImageFormat, Rgb, RgbImage};
use nuono_plugin::{
    ImageOutputFormat, ImageOutputSettings, PluginTaskScope,
    image_output::{ImageOutputSettingsSource, PluginImageOutput},
};
use tokio::sync::RwLock;

use super::{compose_with_output, image::encode_png, renderer::CardRenderer};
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
    assert_eq!(::image::guess_format(&png).unwrap(), ImageFormat::Png);
    let dimensions = ::image::load_from_memory(&png).unwrap().dimensions();

    let mut sizes = Vec::new();
    for jpeg_quality in [20, 95] {
        *source.0.write().await = ImageOutputSettings {
            format: ImageOutputFormat::Jpeg,
            jpeg_quality,
        };
        let jpeg = renderer.render(card.clone()).await.unwrap();
        assert_eq!(::image::guess_format(&jpeg).unwrap(), ImageFormat::Jpeg);
        assert_eq!(
            ::image::load_from_memory(&jpeg).unwrap().dimensions(),
            dimensions
        );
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
    let assets = HashMap::from([(
        "cover".into(),
        encode_png(&RgbImage::from_pixel(160, 90, Rgb([20, 80, 150]))).unwrap(),
    )]);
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
        let image = ::image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(image.get_pixel(0, 0)[3], 0);
        assert!(image.get_pixel(20, 150)[0] < 128, "expected a dark canvas");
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
    let assets = HashMap::from([(
        "cover".into(),
        encode_png(&RgbImage::from_pixel(160, 90, Rgb([20, 80, 150]))).unwrap(),
    )]);
    let png = compose_with_output(&card, &assets, &ImageOutputSettings::default()).unwrap();
    let png = ::image::load_from_memory(&png).unwrap();
    assert_eq!(png.to_rgba8().get_pixel(0, 0)[3], 0);
    let jpeg = compose_with_output(
        &card,
        &assets,
        &ImageOutputSettings {
            format: ImageOutputFormat::Jpeg,
            jpeg_quality: 90,
        },
    )
    .unwrap();
    assert_eq!(::image::guess_format(&jpeg).unwrap(), ImageFormat::Jpeg);
    let jpeg: DynamicImage = ::image::load_from_memory(&jpeg).unwrap();
    assert_eq!(jpeg.dimensions(), png.dimensions());
    assert!(
        jpeg.to_rgb8()
            .get_pixel(0, 0)
            .0
            .iter()
            .all(|channel| *channel >= 245)
    );
}
