//! Share-card rendering: asset preparation, text/images and distinct card layouts.

mod comments;
mod drawing;
mod format;
mod icons;
mod image;
mod limits;
mod link_qr;
#[cfg(test)]
mod output_tests;
mod plain;
mod poster;
mod renderer;
mod text;

pub(crate) use renderer::CardRenderer;

use crate::resolver::{Card, Platform};
use anyhow::{Context, Result, ensure};
use std::collections::HashMap;

/// The single offline entry point validates the full asset budget before choosing a layout.
#[cfg(test)]
fn compose(card: &Card, assets: &HashMap<String, Vec<u8>>) -> Result<Vec<u8>> {
    compose_with_output(card, assets, &nuono_plugin::ImageOutputSettings::default())
}

fn compose_with_output(
    card: &Card,
    assets: &HashMap<String, Vec<u8>>,
    output: &nuono_plugin::ImageOutputSettings,
) -> Result<Vec<u8>> {
    let asset_bytes = assets
        .values()
        .try_fold(0usize, |total, bytes| total.checked_add(bytes.len()))
        .context("card asset byte count overflow")?;
    ensure!(
        asset_bytes <= limits::MAX_ASSET_BYTES,
        "card assets exceed byte limit"
    );
    // X video posts share the poster theme even when the API returns no counts.
    // A card with other body images keeps its full gallery layout.
    let metadata = card.metadata();
    let is_video_post =
        metadata.platform == Some(Platform::Twitter) && metadata.video_cover_url.is_some();
    if (metadata.poster.is_some() || is_video_post)
        && card
            .poster_cover_url()
            .is_some_and(|cover| card.image_urls().all(|image| image == cover))
    {
        poster::render_with_output(card, assets, output)
    } else {
        plain::render_with_output(card, assets, output)
    }
}
