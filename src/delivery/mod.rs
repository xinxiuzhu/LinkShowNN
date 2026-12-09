//! 消息投递：构造图文和媒体消息，保存请求的回复目标与上下文。

mod gallery;
mod media;
mod messages;
mod scoped;
mod target;

pub(crate) use gallery::{
    GalleryDelivery, MAX_GALLERY_IMAGES, gallery_text, gallery_unavailable_text,
};
pub(crate) use media::{media_message, url_media_message};
#[cfg(test)]
pub use messages::card_message;
#[cfg(test)]
pub use messages::image_reply;
pub use messages::{fallback_card_message, image_message, reply_message};
pub(crate) use scoped::{PreparedReply, send_scoped};
pub(crate) use target::ReplyTarget;
