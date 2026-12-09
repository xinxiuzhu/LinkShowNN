//! Bounded, unencrypted MPEG-TS VOD playlists. Remote input never reaches FFmpeg.

use anyhow::{Context, Result, bail, ensure};
use url::Url;

use crate::resolver::url_policy::validate_public_url;

pub(super) const MAX_PLAYLIST_BYTES: usize = 256 * 1024;
const MAX_SEGMENTS: usize = 512;

pub(super) struct Segment {
    pub url: Url,
    pub duration: f64,
    pub discontinuity: bool,
}

pub(super) fn parse(source: &Url, text: &str, maximum_duration: u64) -> Result<Vec<Segment>> {
    ensure!(
        text.len() <= MAX_PLAYLIST_BYTES,
        "HLS playlist is too large"
    );
    let mut lines = text.trim_start_matches('\u{feff}').lines().map(str::trim);
    ensure!(lines.next() == Some("#EXTM3U"), "not an HLS playlist");
    let mut segments = Vec::new();
    let mut pending = None;
    let mut discontinuity = false;
    let mut ended = false;
    let mut duration = 0.0;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some(value) = line.strip_prefix("#EXTINF:") {
            ensure!(
                !ended && pending.is_none(),
                "invalid HLS segment duration order"
            );
            let seconds: f64 = value
                .split(',')
                .next()
                .unwrap_or_default()
                .parse()
                .context("invalid HLS segment duration")?;
            ensure!(
                seconds.is_finite() && seconds > 0.0,
                "invalid HLS segment duration"
            );
            duration += seconds;
            ensure!(duration.is_finite(), "invalid HLS total duration");
            ensure!(
                maximum_duration == 0 || duration <= maximum_duration as f64,
                "HLS duration exceeds configured limit ({maximum_duration} seconds)"
            );
            pending = Some(seconds);
        } else if line == "#EXT-X-ENDLIST" {
            ensure!(!ended && pending.is_none(), "invalid HLS end marker");
            ended = true;
        } else if line == "#EXT-X-DISCONTINUITY" {
            ensure!(!ended, "HLS segment after end marker");
            discontinuity = true;
        } else if line.starts_with("#EXT-X-KEY:") {
            // Only an explicit unencrypted reset is accepted. Never fetch keys.
            ensure!(
                line == "#EXT-X-KEY:METHOD=NONE",
                "encrypted HLS is not supported"
            );
        } else if line.starts_with("#EXT-X-") {
            let allowed = [
                "#EXT-X-VERSION:",
                "#EXT-X-TARGETDURATION:",
                "#EXT-X-MEDIA-SEQUENCE:",
                "#EXT-X-DISCONTINUITY-SEQUENCE:",
                "#EXT-X-PLAYLIST-TYPE:",
                "#EXT-X-PROGRAM-DATE-TIME:",
            ];
            ensure!(
                matches!(
                    line,
                    "#EXT-X-INDEPENDENT-SEGMENTS"
                        | "#EXT-X-ALLOW-CACHE:YES"
                        | "#EXT-X-ALLOW-CACHE:NO"
                ) || allowed.iter().any(|tag| line.starts_with(tag)),
                "unsupported HLS playlist feature"
            );
        } else if line.starts_with('#') {
            continue;
        } else {
            ensure!(!ended, "HLS segment after end marker");
            let seconds = pending.take().context("HLS segment has no duration")?;
            ensure!(
                segments.len() < MAX_SEGMENTS,
                "HLS segment count exceeds {MAX_SEGMENTS}"
            );
            let url = source.join(line).context("invalid HLS segment URL")?;
            validate_public_url(&url)?;
            segments.push(Segment {
                url,
                duration: seconds,
                discontinuity,
            });
            discontinuity = false;
        }
    }
    ensure!(ended, "HLS live or incomplete playlist is not supported");
    ensure!(
        pending.is_none() && !discontinuity,
        "incomplete HLS segment"
    );
    if segments.is_empty() {
        bail!("HLS playlist has no segments");
    }
    Ok(segments)
}

/// Generated names contain no remote URL, credentials or user-controlled path.
pub(super) fn local_playlist(segments: &[Segment]) -> String {
    let target = segments
        .iter()
        .map(|segment| segment.duration.ceil() as u64)
        .max()
        .unwrap_or(1);
    let mut playlist = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{target}\n#EXT-X-MEDIA-SEQUENCE:0\n"
    );
    for (index, segment) in segments.iter().enumerate() {
        if segment.discontinuity {
            playlist.push_str("#EXT-X-DISCONTINUITY\n");
        }
        playlist.push_str(&format!(
            "#EXTINF:{:.6},\nsegment-{index:04}.ts\n",
            segment.duration
        ));
    }
    playlist.push_str("#EXT-X-ENDLIST\n");
    playlist
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliyun_cache_hint_preserves_segments_and_local_playlist() {
        let source = Url::parse("https://cdn.example/video/index.m3u8").unwrap();
        let plain = "#EXTM3U\n#EXTINF:10,\nfirst.ts\n#EXTINF:7.68,\nlast.ts\n#EXT-X-ENDLIST\n";
        let expected = parse(&source, plain, 18).unwrap();
        for hint in ["YES", "NO"] {
            let playlist = plain.replacen(
                "#EXTM3U\n",
                &format!("#EXTM3U\n#EXT-X-ALLOW-CACHE:{hint}\n"),
                1,
            );
            let segments = parse(&source, &playlist, 18).unwrap();
            assert_eq!(segments.len(), 2);
            assert_eq!(segments[0].url, expected[0].url);
            assert_eq!(local_playlist(&segments), local_playlist(&expected));
            assert!(parse(&source, &playlist, 17).is_err());
        }
    }

    #[test]
    fn signed_relative_segments_resolve_against_final_manifest_and_local_names_are_clean() {
        let source = Url::parse("https://cdn.example/final/index.m3u8?token=manifest").unwrap();
        let segments = parse(&source, "#EXTM3U\n#EXTINF:1.5,\na.ts?token=segment\n#EXT-X-DISCONTINUITY\n#EXTINF:2,\n../b.ts\n#EXT-X-ENDLIST\n", 4).unwrap();
        assert_eq!(
            segments[0].url.as_str(),
            "https://cdn.example/final/a.ts?token=segment"
        );
        assert_eq!(segments[1].url.as_str(), "https://cdn.example/b.ts");
        let local = local_playlist(&segments);
        assert!(local.contains("#EXT-X-DISCONTINUITY\n#EXTINF:2.000000,\nsegment-0001.ts"));
        assert!(!local.contains("token") && !local.contains("https://"));
    }

    #[test]
    fn rejects_unbounded_encrypted_external_and_unsupported_inputs() {
        let source = Url::parse("https://cdn.example/index.m3u8").unwrap();
        for text in [
            "<html>blocked</html>",
            "#EXTM3U\n#EXTINF:1,\na.ts\n",
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"key\"\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST",
            "#EXTM3U\n#EXT-X-BYTERANGE:2@0\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST",
            "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST",
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\na.m3u8\n",
            "#EXTM3U\n#EXTINF:NaN,\na.ts\n#EXT-X-ENDLIST",
            "#EXTM3U\n#EXTINF:-1,\na.ts\n#EXT-X-ENDLIST",
            "#EXTM3U\n#EXTINF:1,\nfile:///tmp/secret\n#EXT-X-ENDLIST",
            "#EXTM3U\n#EXTINF:1,\nhttp://127.0.0.1/internal\n#EXT-X-ENDLIST",
            "#EXTM3U\n#EXTINF:1,\nhttp://[::ffff:127.0.0.1]/internal\n#EXT-X-ENDLIST",
            "#EXTM3U\n#EXT-X-ENDLIST\n#EXTINF:1,\na.ts",
        ] {
            assert!(parse(&source, text, 480).is_err(), "{text}");
        }
        let one = "#EXTM3U\n#EXTINF:5,\na.ts\n#EXT-X-ENDLIST";
        assert!(parse(&source, one, 4).is_err());
        assert!(parse(&source, one, 0).is_ok());
        let many = format!(
            "#EXTM3U\n{}#EXT-X-ENDLIST",
            "#EXTINF:1,\na.ts\n".repeat(513)
        );
        assert!(parse(&source, &many, 0).is_err());
    }
}
