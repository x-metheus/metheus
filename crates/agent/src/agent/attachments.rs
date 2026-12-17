use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rig_core::catalog::ModelSpec;
use rig_core::message::{ImageMediaType, MimeType, UserContent};
use rig_ecs::inbox::Attachment;

use metheus_daemon_core::attachments::{PromptAttachment, PromptContent};
use metheus_protocol::conversation::{AttachmentWarning, AttachmentWarningCode};

pub(super) fn inbox_part(
    attachment: PromptAttachment,
    model: &ModelSpec,
) -> Result<Attachment, AttachmentWarning> {
    let warning = |code| AttachmentWarning::new(attachment.id, code);
    let content = match attachment.content {
        PromptContent::Text(text) => UserContent::text(text),
        PromptContent::Unavailable => return Err(warning(AttachmentWarningCode::Unavailable)),
        PromptContent::Image { media_type, bytes } => {
            let image_type = ImageMediaType::from_mime_type(&media_type)
                .ok_or_else(|| warning(AttachmentWarningCode::FormatUnsupported))?;
            if !model.input.image {
                return Err(warning(AttachmentWarningCode::ModelUnsupported));
            }
            UserContent::image_base64(STANDARD.encode(bytes), Some(image_type), None)
        }
    };
    Ok(Attachment {
        label: attachment.name,
        content,
    })
}
