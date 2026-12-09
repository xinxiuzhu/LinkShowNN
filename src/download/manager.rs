//! 媒体下载执行：并发控制、临时文件清理和音视频合流。

use std::{
    net::IpAddr,
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use tokio::net::lookup_host;

use anyhow::{Context, Result, bail};
use reqwest::{Client, Response, header};
use tokio::{
    fs::File,
    io::AsyncWriteExt,
    process::Command,
    sync::{OwnedSemaphorePermit, Semaphore},
};
use tracing::warn;
use url::Url;

use super::{DownloadCandidate, DownloadFormat, Downloaded, MediaKind, hls};
use crate::download::cache;
use crate::download::{reuse, video_store};
use crate::resolver::url_policy::validate_public_url;

const MEDIA_ATTEMPTS_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_MEDIA_SOURCES: usize = 3;

/// A size limit is terminal: another source must not circumvent the user's budget.
#[derive(Debug, thiserror::Error)]
#[error("media exceeds configured size limit ({observed_bytes} > {maximum_bytes} bytes)")]
pub(crate) struct MediaSizeLimit {
    pub(crate) observed_bytes: u64,
    pub(crate) maximum_bytes: u64,
}

#[derive(Debug, thiserror::Error)]
#[error("media download queue is full")]
pub(crate) struct DownloadQueueFull;

#[derive(Debug, thiserror::Error)]
#[error("failed to start ffmpeg; install ffmpeg and ensure it is in PATH: {0}")]
struct FfmpegUnavailable(std::io::Error);

#[derive(Clone)]
pub struct DownloadManager {
    client: Client,
    semaphore: Arc<Semaphore>,
    queue: Arc<Semaphore>,
    cache_checks: Arc<Semaphore>,
    max_bytes: Option<u64>,
    data_dir: PathBuf,
    ffmpeg_bin: std::ffi::OsString,
    cache_max_age: Option<Duration>,
    cache_limit_bytes: u64,
}

impl DownloadManager {
    pub fn new(
        proxy: Option<&str>,
        concurrent: usize,
        queue_limit: usize,
        max_mb: i64,
        data_dir: PathBuf,
    ) -> Result<Self> {
        let max_bytes = if max_mb < 0 {
            None
        } else {
            Some(
                (max_mb as u64)
                    .checked_mul(1024 * 1024)
                    .context("configured media size limit exceeds supported bytes")?,
            )
        };
        let mut builder = Client::builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(180))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy();
        if let Some(proxy) = proxy.filter(|value| !value.trim().is_empty()) {
            builder = builder.proxy(reqwest::Proxy::all(proxy.trim())?);
        }
        Ok(Self {
            client: builder.build()?,
            semaphore: Arc::new(Semaphore::new(concurrent.max(1))),
            queue: Arc::new(Semaphore::new(queue_limit.max(1))),
            cache_checks: Arc::new(Semaphore::new(8)),
            max_bytes,
            data_dir: absolute_dir(data_dir)?,
            ffmpeg_bin: std::env::var_os("NUONO_FFMPEG_BIN").unwrap_or_else(|| "ffmpeg".into()),
            cache_max_age: Some(Duration::from_secs(24 * 3600)),
            cache_limit_bytes: 2048 * 1024 * 1024,
        })
    }

    pub fn try_reserve(&self) -> Option<DownloadReservation> {
        self.reserve_queue()
            .map(|queue_permit| DownloadReservation {
                inner: ReservationWork::Direct {
                    manager: self.clone(),
                    queue_permit,
                },
            })
    }

    pub(crate) fn with_cache_cleanup_hours(mut self, hours: u64) -> Self {
        self.cache_max_age = (hours > 0).then(|| Duration::from_secs(hours.saturating_mul(3600)));
        self
    }

    pub(crate) fn with_cache_max_mb(mut self, megabytes: u64) -> Self {
        self.cache_limit_bytes = megabytes.saturating_mul(1024 * 1024);
        self
    }

    pub(crate) fn cache_limit_bytes(&self) -> u64 {
        self.cache_limit_bytes
    }

    pub(crate) fn try_reserve_for(
        &self,
        candidate: &DownloadCandidate,
    ) -> Option<DownloadReservation> {
        if candidate.kind == MediaKind::Video {
            reuse::reserve(self, candidate).map(|shared| DownloadReservation {
                inner: ReservationWork::Shared(shared),
            })
        } else {
            self.try_reserve()
        }
    }

    pub(super) fn reserve_queue(&self) -> Option<OwnedSemaphorePermit> {
        self.queue.clone().try_acquire_owned().ok()
    }

    pub(super) fn reserve_cache_check(&self) -> Option<OwnedSemaphorePermit> {
        self.cache_checks.clone().try_acquire_owned().ok()
    }

    pub(super) fn maximum_bytes(&self) -> Option<u64> {
        self.max_bytes
    }

    pub(super) fn cache_max_age(&self) -> Option<Duration> {
        self.cache_max_age
    }

    pub(crate) fn media_dir(&self) -> &Path {
        &self.data_dir
    }

    pub(super) async fn download_cached(
        &self,
        candidate: &DownloadCandidate,
        key: &str,
        cache_check: OwnedSemaphorePermit,
    ) -> Result<Downloaded> {
        let cached =
            video_store::lookup(&self.data_dir, key, self.cache_max_age, self.max_bytes).await;
        drop(cache_check);
        match cached {
            Ok(Some(mut media)) => {
                media.reuse = crate::download::model::Reuse::Cached;
                return Ok(media);
            }
            Ok(None) => {}
            Err(error) if error.is::<MediaSizeLimit>() => return Err(error),
            Err(error) => warn!(%error, "video cache could not be read; downloading media"),
        }
        let _queue = self.reserve_queue().ok_or(DownloadQueueFull)?;
        let mut media = self.download_reserved(candidate).await?;
        if media.primary_source || candidate.equivalent_fallbacks {
            match video_store::publish(&self.data_dir, key, &media).await {
                Ok(cached) => media = cached,
                Err(error) => {
                    warn!(%error, "video cache could not be published; delivering downloaded media")
                }
            }
        }
        Ok(media)
    }

    /// 下载媒体本体，保留产物供后续平台上传。
    async fn download_reserved(&self, candidate: &DownloadCandidate) -> Result<Downloaded> {
        let media = self.download_media(candidate).await?;
        // Overlap the guards so cleanup cannot race publication to the sender.
        let mut downloaded = Downloaded::new(media.path().to_owned());
        downloaded.primary_source = media.primary_source;
        media.keep();
        Ok(downloaded)
    }

    async fn download_media(&self, candidate: &DownloadCandidate) -> Result<PendingFile> {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| anyhow::anyhow!("media download semaphore is closed"))?;
        tokio::fs::create_dir_all(&self.data_dir).await?;
        let safe_name = unique_name(&sanitize_name(&candidate.filename)?);
        let output = self.data_dir.join(&safe_name);
        if let DownloadFormat::Hls { maximum_duration } = candidate.format {
            anyhow::ensure!(
                candidate.kind == MediaKind::Video && candidate.audio_url.is_none(),
                "HLS requires a muxed video candidate"
            );
            return self
                .download_hls_sources(candidate, output, maximum_duration)
                .await;
        }
        let video_path = self.data_dir.join(format!(".{safe_name}.video"));
        let video = self.download_sources(candidate, &video_path).await?;
        // Reserve a fresh output before rename/ffmpeg can overwrite it. Never
        // register an existing user file for cancellation cleanup.
        let (mut output, output_file) = PendingFile::create_new(output)?;
        output.primary_source = video.primary_source;
        drop(output_file);
        let Some(audio_url) = candidate.audio_url.as_deref() else {
            // A same-directory rename is short and synchronous: cancellation
            // must not race a detached filesystem job recreating the output.
            std::fs::rename(video.path(), output.path())?;
            return Ok(output);
        };
        let audio_path = self.data_dir.join(format!(".{safe_name}.audio"));
        let audio = self
            .download_stream(audio_url, &candidate.referer, &audio_path)
            .await?;
        self.mux_with_ffmpeg(video.path(), audio.path(), output.path())
            .await?;
        if let Some(max_bytes) = self.max_bytes {
            let size = tokio::fs::metadata(output.path()).await?.len();
            if size > max_bytes {
                return Err(MediaSizeLimit {
                    observed_bytes: size,
                    maximum_bytes: max_bytes,
                }
                .into());
            }
        }
        Ok(output)
    }

    async fn download_sources(
        &self,
        candidate: &DownloadCandidate,
        path: &Path,
    ) -> Result<PendingFile> {
        // All source attempts share this deadline. Each failed stream's owner
        // removes its partial file before the next source can reuse the path.
        tokio::time::timeout(MEDIA_ATTEMPTS_TIMEOUT, async {
            let mut attempted = Vec::new();
            let mut last_error = None;
            for source in std::iter::once(&candidate.url).chain(&candidate.fallback_urls) {
                let source = source.trim();
                if source.is_empty() || attempted.contains(&source) {
                    continue;
                }
                if attempted.len() == MAX_MEDIA_SOURCES {
                    break;
                }
                attempted.push(source);
                match self.download_stream(source, &candidate.referer, path).await {
                    Ok(mut file) => {
                        file.primary_source = source == candidate.url.trim();
                        return Ok(file);
                    }
                    Err(error) if error.downcast_ref::<MediaSizeLimit>().is_some() => {
                        return Err(error);
                    }
                    Err(error) => last_error = Some(error),
                }
            }
            Err(last_error.context("media has no download source")?)
        })
        .await
        .context("media download attempts timed out")?
    }

    async fn download_stream(
        &self,
        source: &str,
        referer: &str,
        path: &Path,
    ) -> Result<PendingFile> {
        let mut transferred = 0;
        self.download_stream_budgeted(source, referer, path, &mut transferred)
            .await
    }

    async fn download_stream_budgeted(
        &self,
        source: &str,
        referer: &str,
        path: &Path,
        transferred: &mut u64,
    ) -> Result<PendingFile> {
        let url = Url::parse(source).context("invalid media URL")?;
        validate_public_url(&url)?;
        let response = self.fetch_public(url, referer).await?;
        if let Some(max_bytes) = self.max_bytes
            && let Some(size) = response.content_length()
            && transferred.saturating_add(size) > max_bytes
        {
            return Err(MediaSizeLimit {
                observed_bytes: transferred.saturating_add(size),
                maximum_bytes: max_bytes,
            }
            .into());
        }
        if response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(|value| value.split(';').next().unwrap_or_default().trim())
            .is_some_and(|mime| {
                mime.eq_ignore_ascii_case("text/html")
                    || mime.eq_ignore_ascii_case("application/json")
                    || mime.eq_ignore_ascii_case("application/vnd.apple.mpegurl")
                    || mime.eq_ignore_ascii_case("application/x-mpegurl")
            })
        {
            bail!("media source returned HTML, JSON or a playlist instead of media");
        }
        let (pending, file) = PendingFile::create_new(path.to_path_buf())?;
        // Declared after the owner so cancellation closes the file first.
        let mut file = File::from_std(file);
        let mut stream = response.bytes_stream();
        use futures_util::StreamExt;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(reqwest::Error::without_url)?;
            *transferred = transferred.saturating_add(chunk.len() as u64);
            if let Some(max_bytes) = self.max_bytes
                && *transferred > max_bytes
            {
                return Err(MediaSizeLimit {
                    observed_bytes: *transferred,
                    maximum_bytes: max_bytes,
                }
                .into());
            }
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        Ok(pending)
    }

    async fn download_hls_sources(
        &self,
        candidate: &DownloadCandidate,
        output: PathBuf,
        maximum_duration: u64,
    ) -> Result<PendingFile> {
        // A failed CDN attempt cannot reset the cumulative network/file budget.
        let mut transferred = 0;
        tokio::time::timeout(MEDIA_ATTEMPTS_TIMEOUT, async {
            let mut attempted = Vec::new();
            let mut last_error = None;
            for source in std::iter::once(&candidate.url).chain(&candidate.fallback_urls) {
                let source = source.trim();
                if source.is_empty() || attempted.contains(&source) {
                    continue;
                }
                if attempted.len() == MAX_MEDIA_SOURCES {
                    break;
                }
                attempted.push(source);
                match self
                    .download_hls(
                        source,
                        &candidate.referer,
                        &output,
                        maximum_duration,
                        &mut transferred,
                    )
                    .await
                {
                    Ok(mut file) => {
                        file.primary_source = source == candidate.url.trim();
                        return Ok(file);
                    }
                    Err(error)
                        if error.is::<MediaSizeLimit>() || error.is::<FfmpegUnavailable>() =>
                    {
                        return Err(error);
                    }
                    Err(error) => last_error = Some(error),
                }
            }
            Err(last_error.context("media has no HLS download source")?)
        })
        .await
        .context("HLS download and remux timed out")?
    }

    async fn download_hls(
        &self,
        source: &str,
        referer: &str,
        output: &Path,
        maximum_duration: u64,
        transferred: &mut u64,
    ) -> Result<PendingFile> {
        use futures_util::StreamExt;
        let response = self
            .fetch_public(Url::parse(source).context("invalid HLS URL")?, referer)
            .await?;
        let final_url = response.url().clone();
        anyhow::ensure!(
            response
                .content_length()
                .is_none_or(|size| size <= hls::MAX_PLAYLIST_BYTES as u64),
            "HLS playlist is too large"
        );
        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(reqwest::Error::without_url)?;
            anyhow::ensure!(
                bytes.len().saturating_add(chunk.len()) <= hls::MAX_PLAYLIST_BYTES,
                "HLS playlist is too large"
            );
            bytes.extend_from_slice(&chunk);
        }
        let segments = hls::parse(
            &final_url,
            std::str::from_utf8(&bytes).context("invalid HLS encoding")?,
            maximum_duration,
        )?;
        // All remote URLs were parsed before downloading. TempDir owns every
        // segment and the generated local manifest, including cancellation.
        let scratch = tempfile::Builder::new()
            .prefix(".hls-")
            .tempdir_in(&self.data_dir)?;
        for (index, segment) in segments.iter().enumerate() {
            let path = scratch.path().join(format!("segment-{index:04}.ts"));
            let file = self
                .download_stream_budgeted(segment.url.as_str(), referer, &path, transferred)
                .await?;
            // Reject a disguised HTML/playlist response even with octet-stream
            // MIME. This contract accepts 188-byte TS, not nested local inputs.
            let mut header = [0; 188 * 3];
            std::io::Read::read_exact(&mut std::fs::File::open(file.path())?, &mut header)
                .context("HLS segment is too short for MPEG-TS")?;
            anyhow::ensure!(
                [0, 188, 376]
                    .into_iter()
                    .all(|offset| header[offset] == 0x47),
                "HLS segment is not MPEG-TS"
            );
            file.keep(); // The enclosing TempDir owns the complete local batch.
        }
        let playlist = scratch.path().join("local.m3u8");
        std::fs::write(&playlist, hls::local_playlist(&segments))?;
        let (pending, file) = PendingFile::create_new(output.to_owned())?;
        drop(file);
        let mut command = Command::new(&self.ffmpeg_bin);
        // 隔离标准输入，防止后台进程组中的 ffmpeg 触碰控制终端触发 SIGTTIN/SIGTTOU 挂起整个进程组。
        command.stdin(Stdio::null()).kill_on_drop(true);
        let result = command
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-protocol_whitelist",
                "file",
                "-allowed_extensions",
                "ts",
                "-i",
            ])
            .arg(&playlist)
            .args([
                "-map",
                "0:v:0",
                "-map",
                "0:a:0?",
                "-c",
                "copy",
                "-movflags",
                "+faststart",
                "-f",
                "mp4",
            ])
            .arg(pending.path())
            .output()
            .await
            .map_err(FfmpegUnavailable)?;
        anyhow::ensure!(
            result.status.success(),
            "local HLS remux failed: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        );
        let size = std::fs::metadata(pending.path())?.len();
        anyhow::ensure!(size > 0, "HLS remux produced an empty file");
        if let Some(max_bytes) = self.max_bytes
            && size > max_bytes
        {
            return Err(MediaSizeLimit {
                observed_bytes: size,
                maximum_bytes: max_bytes,
            }
            .into());
        }
        Ok(pending)
    }

    async fn mux_with_ffmpeg(&self, video: &Path, audio: &Path, output: &Path) -> Result<()> {
        let mut command = Command::new(&self.ffmpeg_bin);
        // 隔离标准输入并关闭交互模式，防止后台进程组中的 ffmpeg 触碰终端挂起整个宿主进程组。
        command.stdin(Stdio::null()).kill_on_drop(true);
        let result = tokio::time::timeout(
            Duration::from_secs(5 * 60),
            command
                .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
                .args(["-i"])
                .arg(video)
                .args(["-i"])
                .arg(audio)
                .args([
                    "-map",
                    "0:v:0",
                    "-map",
                    "1:a:0",
                    "-c",
                    "copy",
                    "-movflags",
                    "+faststart",
                ])
                .arg(output)
                .output(),
        )
        .await
        .context("ffmpeg timed out after 5 minutes")?
        .context("failed to start ffmpeg; install ffmpeg and ensure it is in PATH")?;
        if !result.status.success() {
            let message = String::from_utf8_lossy(&result.stderr);
            bail!("ffmpeg failed: {}", message.trim());
        }
        Ok(())
    }

    async fn fetch_public(&self, source: Url, referer: &str) -> Result<Response> {
        let mut current = source;
        for _ in 0..=5 {
            validate_public_url(&current)?;
            validate_resolved_addresses(&current).await?;
            let response = self
                .client
                .get(current.clone())
                .header(
                    header::USER_AGENT,
                    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/131 Safari/537.36",
                )
                .header(header::REFERER, referer)
                .send()
                .await.map_err(reqwest::Error::without_url)?;
            if response.status().is_redirection() {
                let location = response
                    .headers()
                    .get(header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .context("media redirect has no Location")?;
                current = current.join(location)?;
                continue;
            }
            return Ok(response
                .error_for_status()
                .map_err(reqwest::Error::without_url)?);
        }
        bail!("media URL redirected too many times")
    }
}

async fn validate_resolved_addresses(url: &Url) -> Result<()> {
    let host = url.host_str().context("media URL has no hostname")?;
    if host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok() {
        return Ok(());
    }
    let port = url
        .port_or_known_default()
        .context("media URL has no port")?;
    let mut found = false;
    for address in lookup_host((host, port)).await? {
        found = true;
        let mut literal = url.clone();
        literal
            .set_host(Some(&address.ip().to_string()))
            .map_err(|_| anyhow::anyhow!("resolved media IP is invalid"))?;
        validate_public_url(&literal)?;
    }
    if !found {
        bail!("media hostname resolved to no addresses");
    }
    Ok(())
}

pub struct DownloadReservation {
    inner: ReservationWork,
}

enum ReservationWork {
    Direct {
        manager: DownloadManager,
        queue_permit: OwnedSemaphorePermit,
    },
    Shared(reuse::SharedReservation),
}

impl DownloadReservation {
    pub async fn download(self, candidate: &DownloadCandidate) -> Result<Downloaded> {
        match self.inner {
            ReservationWork::Direct {
                manager,
                queue_permit,
            } => {
                let result = manager.download_reserved(candidate).await;
                drop(queue_permit);
                result
            }
            ReservationWork::Shared(shared) => shared.download(candidate).await,
        }
    }
}

#[cfg(test)]
#[path = "reuse_tests.rs"]
mod reuse_tests;

/// Owns only a file created by this download. Drop is synchronous because the
/// runtime may be shutting down and cannot guarantee another cleanup task runs.
struct PendingFile {
    path: PathBuf,
    remove_on_drop: bool,
    _lease: Arc<cache::MediaLease>,
    primary_source: bool,
}

impl PendingFile {
    fn create_new(path: PathBuf) -> Result<(Self, std::fs::File)> {
        let lease = cache::lease(&path);
        // Synchronous creation closes the cancellation window between the OS
        // creating the file and an async caller acquiring its cleanup guard.
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok((
            Self {
                path,
                remove_on_drop: true,
                _lease: lease,
                primary_source: true,
            },
            file,
        ))
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn keep(mut self) -> PathBuf {
        self.remove_on_drop = false;
        std::mem::take(&mut self.path)
    }
}

impl Drop for PendingFile {
    fn drop(&mut self) {
        if self.remove_on_drop
            && let Err(error) = std::fs::remove_file(&self.path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            warn!(path = %self.path.display(), error = %error,
                "cancelled media file cleanup failed");
        }
    }
}

fn absolute_dir(dir: PathBuf) -> Result<PathBuf> {
    if dir.is_absolute() {
        return Ok(dir);
    }
    let home = std::env::var_os("HOME")
        .or_else(|| {
            if cfg!(target_os = "windows") {
                std::env::var_os("USERPROFILE")
            } else {
                None
            }
        })
        .map(PathBuf::from);
    if matches!(dir.components().next(), Some(Component::Normal(name)) if name.to_string_lossy().starts_with('~'))
    {
        return resolve_media_path(&dir, Path::new(""), home.as_deref());
    }
    let base = std::env::current_dir().context("failed to resolve current directory")?;
    resolve_media_path(&dir, &base, home.as_deref())
}

/// Expand only the current user's home marker and normalize without requiring
/// the output directory to exist. Explicit inputs keep tests independent of HOME.
fn resolve_media_path(dir: &Path, base: &Path, home: Option<&Path>) -> Result<PathBuf> {
    let mut parts = dir.components();
    let expanded = match parts.next() {
        Some(Component::Normal(name)) if name == "~" => {
            let home =
                home.context("media directory uses '~' but home directory is unavailable")?;
            if !home.is_absolute() {
                bail!("media home directory must be an absolute path");
            }
            home.join(parts.as_path())
        }
        Some(Component::Normal(name)) if name.to_string_lossy().starts_with('~') => {
            bail!("media directory supports '~/' but not '~user' paths");
        }
        _ => dir.to_path_buf(),
    };
    // Preserve absolute paths: removing `..` lexically changes their meaning
    // when a preceding component is a symbolic link.
    if expanded.is_absolute() {
        return Ok(expanded);
    }
    let rooted = base.join(expanded);
    let mut resolved = PathBuf::new();
    for part in rooted.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if !resolved.pop() {
                    bail!("media directory escapes the filesystem root");
                }
            }
            other => resolved.push(other),
        }
    }
    if !resolved.is_absolute() {
        bail!("media directory must resolve to an absolute path");
    }
    Ok(resolved)
}

fn sanitize_name(name: &str) -> Result<String> {
    let safe_name = name
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'))
        .take(80)
        .collect::<String>();
    if safe_name.is_empty() {
        bail!("media filename is empty");
    }
    Ok(safe_name)
}

fn unique_name(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, extension)) => format!("{stem}.{}.{}", uuid::Uuid::new_v4(), extension),
        None => format!("{name}.{}", uuid::Uuid::new_v4()),
    }
}

#[cfg(test)]
mod tests {
    use super::{DownloadManager, PendingFile, absolute_dir, resolve_media_path, sanitize_name};
    use std::path::{Path, PathBuf};

    #[test]
    fn sanitizes_download_names() {
        assert_eq!(
            sanitize_name("../../video file?.mp4").unwrap(),
            "....videofile.mp4"
        );
        assert!(sanitize_name(" ??? ").is_err());
    }

    #[test]
    fn resolves_relative_media_dir_to_absolute_path() {
        let resolved = absolute_dir(PathBuf::from("./data/LinkShowNN/media")).unwrap();
        assert!(resolved.is_absolute());
        assert!(resolved.ends_with("data/LinkShowNN/media"));

        let absolute = PathBuf::from("/tmp/nuono-media");
        assert_eq!(absolute_dir(absolute.clone()).unwrap(), absolute);
    }

    #[test]
    fn expands_current_home_before_resolving_the_media_directory() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("Nuono");
        let home = root.path().join("home");
        assert_eq!(
            resolve_media_path(Path::new("~/Downloads/LinkShowNN"), &base, Some(&home)).unwrap(),
            home.join("Downloads/LinkShowNN")
        );
        assert_eq!(
            resolve_media_path(Path::new("~"), &base, Some(&home)).unwrap(),
            home
        );
    }

    #[test]
    fn rejects_missing_home_and_other_users_instead_of_creating_literal_tilde_dirs() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path();
        let missing = resolve_media_path(Path::new("~/Downloads"), base, None).unwrap_err();
        assert!(
            missing
                .to_string()
                .contains("home directory is unavailable")
        );
        for input in ["~another/Downloads", "~another", "~Downloads"] {
            let error = resolve_media_path(Path::new(input), base, Some(base)).unwrap_err();
            assert!(error.to_string().contains("not '~user'"));
        }
        assert!(
            resolve_media_path(Path::new("~/Downloads"), base, Some(Path::new("home"))).is_err()
        );
    }

    #[test]
    fn preserves_absolute_paths_and_resolves_relative_directories_without_existing_paths() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("Nuono");
        assert_eq!(
            resolve_media_path(Path::new("./data/../media"), &base, None).unwrap(),
            base.join("media")
        );
        let absolute = root.path().join("downloads/./old/../LinkShowNN");
        assert_eq!(
            resolve_media_path(&absolute, &base, None).unwrap(),
            absolute
        );
        let filesystem_root = root.path().ancestors().last().unwrap();
        assert!(resolve_media_path(Path::new(".."), filesystem_root, None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn absolute_and_home_paths_preserve_parent_components_after_symlinks() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target/child");
        std::fs::create_dir_all(&target).unwrap();
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let configured = link.join("../media");
        let resolved = resolve_media_path(&configured, Path::new(""), None).unwrap();
        assert_eq!(resolved, configured);
        std::fs::create_dir_all(&resolved).unwrap();
        assert!(root.path().join("target/media").is_dir());
        assert!(!root.path().join("media").exists());
        let home_resolved =
            resolve_media_path(Path::new("~/../other"), Path::new(""), Some(&link)).unwrap();
        std::fs::create_dir_all(home_resolved).unwrap();
        assert!(root.path().join("target/other").is_dir());
        assert!(!root.path().join("other").exists());
    }

    #[test]
    fn media_size_configuration_keeps_negative_unlimited_and_rejects_overflow() {
        let directory = tempfile::tempdir().unwrap();
        for (limit, expected) in [(-1, None), (0, Some(0)), (1, Some(1024 * 1024))] {
            let manager =
                DownloadManager::new(None, 1, 1, limit, directory.path().to_owned()).unwrap();
            assert_eq!(manager.max_bytes, expected);
        }
        let error = DownloadManager::new(None, 1, 1, i64::MAX, directory.path().to_owned())
            .err()
            .unwrap();
        assert!(
            error
                .to_string()
                .contains("size limit exceeds supported bytes")
        );
    }

    #[tokio::test]
    async fn cancelling_media_work_removes_unpublished_files() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = [".request.video", ".request.audio", "request.mp4"]
            .into_iter()
            .map(|name| dir.path().join(name))
            .collect();
        let task_paths = paths.clone();
        let (started, ready) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let _pending: Vec<_> = task_paths
                .into_iter()
                .map(|path| {
                    let (pending, file) = PendingFile::create_new(path).unwrap();
                    drop(file);
                    pending
                })
                .collect();
            started.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        ready.await.unwrap();
        assert!(paths.iter().all(|path| path.exists()));
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(paths.iter().all(|path| !path.exists()));
    }

    #[test]
    fn published_media_survives_while_existing_files_are_never_claimed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("published.mp4");
        let (pending, file) = PendingFile::create_new(path.clone()).unwrap();
        drop(file);
        assert_eq!(pending.keep(), path);
        std::fs::write(&path, b"already owned").unwrap();
        assert!(PendingFile::create_new(path.clone()).is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"already owned");
    }
}

#[cfg(test)]
#[path = "transport_tests.rs"]
mod transport_tests;
