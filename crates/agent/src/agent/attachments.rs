use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rig_core::catalog::ModelSpec;
use rig_core::message::{ImageMediaType, MimeType, UserContent};
use rig_ecs::inbox::Attachment;
use serde::Serialize;
use uuid::Uuid;

use metheus_daemon_core::attachments::{Metadata, Stored, image_format};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Warning {
    attachment_id: Uuid,
    code: &'static str,
    message: &'static str,
}

pub(super) fn inbox_part(attachment: Stored, model: &ModelSpec) -> Result<Attachment, Warning> {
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
    let warning = |code, message| Warning {
        attachment_id: id,
        code,
        message,
    };
    let unavailable = || {
        warning(
            "attachment_unavailable",
            "attachment content is missing, invalid, or exceeds its limits",
        )
    };
    let content = if media_type == "text/plain" {
        let text = content
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .ok_or_else(unavailable)?;
        UserContent::text(text)
    } else {
        let Some(image_type) =
            image_format(&media_type).and_then(|_| ImageMediaType::from_mime_type(&media_type))
        else {
            return Err(warning(
                "attachment_format_unsupported",
                "the daemon does not support this attachment format",
            ));
        };
        let bytes = content.ok_or_else(unavailable)?;
        if !model.input.image {
            return Err(warning(
                "attachment_model_unsupported",
                "the selected model does not accept image attachments",
            ));
        }
        UserContent::image_base64(STANDARD.encode(bytes), Some(image_type), None)
    };
    Ok(Attachment {
        label: name,
        content,
    })
}
