//! 媒体下载调度：候选筛选、并发预约、后台任务与用户可见的失败通知。
//!
//! 下载和合并本身在 [`crate::download`]；这里只决定要不要下、能不能下，以及
//! 把结果送回聊天。消息编码在 [`crate::delivery`]，目标和路由由 SDK 处理。

use std::sync::{Arc, Mutex};

use nuono_plugin::{PluginTaskScope, SendableMessage, prelude::*};
use tracing::{debug, info, warn};

use crate::delivery;
use crate::runtime::state::RuntimeState;
use crate::{
    download::{DownloadCandidate, DownloadReservation, Downloaded, MediaKind, MediaSizeLimit},
    resolver::Resolved,
};

/// Start downloading immediately, but keep every follow-up behind this card's
/// confirmed send. Dropping the returned handle closes the gate.
pub fn schedule(
    state: &Arc<Mutex<RuntimeState>>,
    event: &Event<'_>,
    resolved: &Resolved,
    maximum_duration: u64,
) -> Option<CardFirst> {
    let (transport, delivery_slots, bot, tasks, media_links) = {
        let state = state.lock().ok()?;
        (
            state.config.media_transport.clone(),
            state.media_delivery_slots.clone()?,
            state.host_bot.clone()?,
            state.tasks.clone()?,
            state.media_links.clone(),
        )
    };
    let target = delivery::ReplyTarget::new(bot, event).ok()?;
    let (confirmed, wait_for_card) = tokio::sync::oneshot::channel();
    let first = CardFirst {
        target: target.clone(),
        confirmed,
        tasks: tasks.clone(),
    };
    let Some(candidate) = resolved.download_candidate(maximum_duration) else {
        let reason = resolved.skip_reason(maximum_duration);
        if let Ok(mut state) = state.lock() {
            state.metrics.skip(reason.as_ref());
        }
        debug!(maximum_duration, "没有符合条件的媒体，跳过下载");
        let notice = reason?.message();
        return schedule_notice(&tasks, target, wait_for_card, notice).then_some(first);
    };
    let media_kind = match candidate.kind {
        MediaKind::Video => "video",
        MediaKind::Audio => "audio",
    };
    debug!(filename = %candidate.filename, media_kind,
        has_separate_audio = candidate.audio_url.is_some(),
        "已选定待下载媒体");
    let reservation = match reserve(state, &candidate) {
        Ok(reservation) => reservation,
        Err(notice) => {
            return schedule_notice(&tasks, target, wait_for_card, notice.into()).then_some(first);
        }
    };
    let filename = candidate.filename.clone();
    let stats = state.clone();
    info!(
        "{}下载已排队",
        if candidate.kind == MediaKind::Video {
            "视频"
        } else {
            "音频"
        }
    );
    debug!(filename = %filename, media_kind, "已创建媒体下载任务");
    tasks.try_spawn("media-download", async move {
        let download = async {
            match reservation.download(&candidate).await {
                Ok(media) => {
                    if let Ok(mut state) = stats.lock() {
                        state.metrics.complete();
                        state.metrics.reuse(media.reuse);
                    }
                    debug!(filename = %filename, media_kind, reuse = ?media.reuse, path = %media.path.display(), "媒体已准备好，等待发送");
                    Ok(media)
                }
                Err(error) => {
                    if let Ok(mut state) = stats.lock() {
                        if error.is::<crate::download::DownloadQueueFull>() {
                            state.metrics.skip(None);
                        } else {
                            state.metrics.fail(&error);
                        }
                    }
                    warn!(error = %error, "媒体下载失败");
                    Err(error)
                }
            }
        };
        if let Some(result) = after_card(wait_for_card, download).await {
            debug!(filename = %filename, media_kind, media_transport = %transport,
                "卡片接口已确认，开始发送媒体或下载失败提示");
            // Encode only after the card is confirmed: completed downloads wait
            // on disk, without retaining large Base64 strings behind the gate.
            let (sent, result_kind) = match result {
                Ok(media) => {
                    (send_media(
                        &target,
                        &candidate,
                        &media,
                        &transport,
                        &media_links,
                        &delivery_slots,
                    )
                    .await, "media")
                }
                Err(error) => (target.send_confirmed(failure_notice(&error, candidate.kind).into()).await, "failure_notice"),
            };
            match sent {
                // OneBot 的 echo 确认由宿主统一报告；原生路由保留插件自己的业务结果。
                Ok(()) if !target.is_onebot() => info!(
                    "{}接口已确认", if result_kind == "media" { "媒体发送" } else { "下载失败提示发送" }),
                Ok(()) => debug!(filename = %filename, media_kind, result_kind,
                    "{}接口已确认", if result_kind == "media" { "媒体发送" } else { "下载失败提示发送" }),
                Err(error) => {
                    warn!(error = %error, "{}未确认", if result_kind == "media" { "媒体发送" } else { "下载失败提示发送" });
                    if error.to_string().contains("delivery budget") {
                        let notice = "媒体超过 64 MiB 内容传输上限，已放弃发送。可将媒体传输方式改为短时效 URL，或使用本地路径并确保 OneBot 能读取共享目录。";
                        if let Err(error) = target.send_confirmed(notice.into()).await {
                            warn!(error = %error, "媒体大小超限提示发送未确认");
                        }
                    }
                }
            }
        } else {
            debug!(filename = %filename, media_kind,
                "卡片发送未确认，取消后续媒体发送");
        }
        // This request's media lease is released before trimming; other chats using the
        // same file keep their own leases, and a URL send retains its own copy until the
        // signed link expires.
        let cleaner = stats.lock().ok().map(|state| state.cache_cleaner.clone());
        if let Some(cleaner) = cleaner {
            cleaner.request_capacity_check().await;
        }
    }).then_some(first)
}

fn schedule_notice(
    tasks: &Arc<PluginTaskScope>,
    target: delivery::ReplyTarget,
    wait_for_card: tokio::sync::oneshot::Receiver<()>,
    notice: String,
) -> bool {
    tasks.try_spawn("media-skip-notice", async move {
        if let Some(notice) = after_card(wait_for_card, std::future::ready(notice)).await {
            debug!(reason = %notice, "卡片接口已确认，发送跳过下载的提示");
            if let Err(error) = target.send_confirmed(notice.into()).await {
                warn!(error = %error, "跳过下载的提示发送未确认");
            }
        }
    })
}

/// The same receipt-bearing path handles video and MP3 voice. Unknown outcomes
/// are errors and never trigger a second media send or a local-path fallback.
///
/// `url` is an optimization, not a new failure mode: if the host cannot sign a link the
/// send falls back to the always-compatible Base64 transport instead of dropping media.
async fn send_media(
    target: &delivery::ReplyTarget,
    candidate: &DownloadCandidate,
    media: &Downloaded,
    transport: &str,
    media_links: &nuono_plugin::media_link::PluginMediaLinks,
    delivery_slots: &tokio::sync::Semaphore,
) -> anyhow::Result<()> {
    use anyhow::Context;
    let _permit = delivery_slots
        .acquire()
        .await
        .context("media delivery scope closed")?;
    let mut link_expiry = None;
    let message = if transport == "url" {
        // The host signs a short-lived link for this exact route; the gateway then
        // fetches the file instead of receiving a multi-megabyte Base64 string.
        match media_links.link_for(target.route(), &media.path).await {
            Ok(link) => {
                link_expiry = Some(link.expires_at);
                delivery::url_media_message(candidate, &link.url).await?
            }
            Err(error) => {
                warn!(error = %error, "媒体链接不可用，回退到 base64 传输");
                delivery::media_message(candidate, &media.path, "base64").await?
            }
        }
    } else {
        delivery::media_message(candidate, &media.path, transport).await?
    };
    // The gateway fetches the URL asynchronously after accepting the message, and an
    // unknown receipt may still mean it was accepted: retain the lease until the token
    // expires in both cases. One plain runtime task per link keeps this out of the
    // plugin's task slots, which must keep serving downloads and sends.
    if let Some(expiry) = link_expiry {
        retain_until(media, expiry);
    }
    target.send_confirmed(message).await
}

/// Keep a downloaded file alive while its signed URL might still be fetched.
fn retain_until(media: &Downloaded, expires_at: std::time::SystemTime) {
    let remaining = expires_at
        .duration_since(std::time::SystemTime::now())
        .unwrap_or_default();
    if remaining.is_zero() {
        return;
    }
    let guard = media.clone();
    tokio::spawn(async move {
        tokio::time::sleep(remaining).await;
        drop(guard);
    });
}

pub struct CardFirst {
    target: delivery::ReplyTarget,
    confirmed: tokio::sync::oneshot::Sender<()>,
    tasks: Arc<PluginTaskScope>,
}

impl CardFirst {
    /// The scoped send is cancelled on plugin shutdown. Never retry an unknown
    /// receipt: the platform might already have accepted the image.
    pub async fn send(self, message: SendableMessage) -> anyhow::Result<()> {
        self.send_prepared(delivery::PreparedReply::Message(message))
            .await
    }

    pub(crate) async fn send_gallery(
        self,
        gallery: delivery::GalleryDelivery,
    ) -> anyhow::Result<()> {
        self.send_prepared(delivery::PreparedReply::Gallery(gallery))
            .await
    }

    async fn send_prepared(self, reply: delivery::PreparedReply) -> anyhow::Result<()> {
        let Self {
            target,
            confirmed,
            tasks,
        } = self;
        delivery::send_scoped(target, tasks, reply).await?;
        let _ = confirmed.send(());
        Ok(())
    }
}

/// Poll both futures concurrently, releasing the result only after the card
/// receipt. A closed gate cancels pending work instead of sending it alone.
async fn after_card<T>(
    confirmed: tokio::sync::oneshot::Receiver<()>,
    work: impl std::future::Future<Output = T>,
) -> Option<T> {
    tokio::try_join!(async { confirmed.await.map_err(|_| ()) }, async {
        Ok::<_, ()>(work.await)
    },)
    .ok()
    .map(|(_, result)| result)
}

fn reserve(
    state: &Arc<Mutex<RuntimeState>>,
    candidate: &DownloadCandidate,
) -> std::result::Result<DownloadReservation, &'static str> {
    let mut guard = state
        .lock()
        .map_err(|_| "媒体下载状态不可用，已跳过下载，仅发送图文。")?;
    guard.metrics.candidate();
    let Some(manager) = guard.downloads.clone() else {
        guard.metrics.skip(None);
        warn!("下载器未就绪，已跳过媒体下载");
        return Err("媒体下载器未就绪，已跳过下载，仅发送图文。");
    };
    let Some(reservation) = manager.try_reserve_for(candidate) else {
        guard.metrics.skip(None);
        warn!("媒体下载队列已满，已跳过本次下载");
        return Err(if candidate.kind == MediaKind::Video {
            "媒体处理繁忙，已跳过视频，仅发送图文。"
        } else {
            "媒体下载队列已满，已跳过下载，仅发送图文。"
        });
    };
    guard.metrics.queue();
    Ok(reservation)
}

/// 体积超限是配置可调的，单独提示；其余归为通用失败。
fn failure_notice(error: &anyhow::Error, kind: MediaKind) -> String {
    if error.is::<crate::download::DownloadQueueFull>() {
        return "媒体下载队列已满，已跳过下载，仅发送图文。".into();
    }
    let name = match kind {
        MediaKind::Video => "视频",
        MediaKind::Audio => "音频",
    };
    if let Some(limit) = error.downcast_ref::<MediaSizeLimit>() {
        let maximum = if limit.maximum_bytes % (1024 * 1024) == 0 {
            format!("{} MB", limit.maximum_bytes / (1024 * 1024))
        } else {
            format!("{} 字节", limit.maximum_bytes)
        };
        format!("{name}文件大小超过配置上限（{maximum}），已停止下载，仅发送图文。")
    } else {
        format!("{name}下载失败，已放弃发送{name}。")
    }
}

#[cfg(test)]
mod tests;
