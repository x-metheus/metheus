use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rig_core::catalog::ModelSpec;
use rig_core::message::{ImageMediaType, MimeType, UserContent};
use rig_ecs::inbox::Attachment;

use metheus_daemon_core::attachments::{Metadata, Stored, image_format};
use metheus_protocol::conversation::{AttachmentWarning, AttachmentWarningCode};

pub(super) fn inbox_part(
    attachment: Stored,
    model: &ModelSpec,
) -> Result<Attachment, AttachmentWarning> {
    let Stored {
        metadata:
            Metadata {
                id,
                name,
                media_type,
                ..
            },
        content,
    } = attachment;
    let warning = |code| AttachmentWarning::new(id, code);
    let unavailable = || warning(AttachmentWarningCode::Unavailable);
    let content = if media_type == "text/plain" {
        let text = content
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .ok_or_else(unavailable)?;
        UserContent::text(text)
    } else {
        let Some(image_type) =
            image_format(&media_type).and_then(|_| ImageMediaType::from_mime_type(&media_type))
        else {
            return Err(warning(AttachmentWarningCode::FormatUnsupported));
        };
        let bytes = content.ok_or_else(unavailable)?;
        if !model.input.image {
            return Err(warning(AttachmentWarningCode::ModelUnsupported));
        }
        UserContent::image_base64(STANDARD.encode(bytes), Some(image_type), None)
    };
    Ok(Attachment {
        label: name,
        content,
    })
}
