//! Match the basename and any declared type against the bytes before publication.

use anyhow::{Result, ensure};
use metheus_protocol::library::{MAX_DOCUMENT_BYTES, MAX_IMAGE_BYTES};

use super::{
    IMAGE_DIMENSION, Upload, UploadError,
    archive::{DOCX, ODS, PPTX, XLS, XLSX, verify_office},
};
use crate::attachments::{decode_static_image, image_format};
use crate::store::knowledge::{
    AssetOrigin, DocumentSource, NewDocument, ParseStatus, TEXT_PARSER_VERSION,
    markdown::decode_text,
};
use uuid::Uuid;

#[derive(Clone, Copy)]
pub(in crate::store::knowledge) struct Format {
    pub media_type: &'static str,
    pub parser: &'static str,
    pub status: ParseStatus,
}

impl Format {
    pub fn for_upload(upload: &Upload) -> Result<Self> {
        Self::for_file(&upload.filename, upload.media_type.as_deref())
    }

    pub(in crate::store::knowledge) fn for_file(
        name: &str,
        declared: Option<&str>,
    ) -> Result<Self> {
        ensure!(
            name.len() <= 255
                && !name.contains(['/', '\\', ':'])
                && !name.chars().any(char::is_control)
                && name.trim() == name,
            UploadError::Invalid
        );
        let (stem, extension) = name.rsplit_once('.').ok_or(UploadError::Invalid)?;
        ensure!(
            !stem.trim_matches(['.', ' ']).is_empty(),
            UploadError::Invalid
        );
        let media_type = match extension.to_ascii_lowercase().as_str() {
            "txt" | "text" | "log" | "rs" | "c" | "cpp" | "h" | "hpp" | "cs" | "swift" | "go"
            | "java" | "kt" | "rb" | "py" | "php" | "js" | "jsx" | "ts" | "tsx" | "css" | "sql"
            | "sh" | "toml" | "ini" => "text/plain",
            "md" | "markdown" | "mdown" => "text/markdown",
            "csv" => "text/csv",
            "yaml" | "yml" => "application/yaml",
            "json" => "application/json",
            "docx" => DOCX,
            "pptx" => PPTX,
            "xlsx" => XLSX,
            "xls" => XLS,
            "ods" => ODS,
            "pdf" => "application/pdf",
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            _ => return Err(UploadError::Invalid.into()),
        };
        if let Some(declared) = declared {
            let mime = declared
                .parse::<mime::Mime>()
                .map_err(|_| UploadError::Invalid)?;
            ensure!(
                mime.essence_str() == media_type || mime == mime::APPLICATION_OCTET_STREAM,
                UploadError::Invalid
            );
        }
        let (parser, status) = if media_type == "application/pdf" {
            (super::super::pdf::VERSION, ParseStatus::Pending)
        } else if matches!(media_type, DOCX | PPTX | XLSX | XLS | ODS) {
            (
                match media_type {
                    DOCX => super::DOCX_PARSER_VERSION,
                    PPTX => super::PPTX_PARSER_VERSION,
                    _ => super::spreadsheet::VERSION,
                },
                ParseStatus::Pending,
            )
        } else if image_format(media_type).is_some() {
            (super::IMAGE_VERSION, ParseStatus::NeedsOcr)
        } else {
            (TEXT_PARSER_VERSION, ParseStatus::Pending)
        };
        Ok(Self {
            media_type,
            parser,
            status,
        })
    }

    pub fn limit(self) -> usize {
        if image_format(self.media_type).is_some() {
            MAX_IMAGE_BYTES
        } else {
            MAX_DOCUMENT_BYTES
        }
    }

    pub fn verify(self, bytes: &[u8]) -> Result<()> {
        if let Some(format) = image_format(self.media_type) {
            ensure!(
                image::guess_format(bytes).ok() == Some(format)
                    && decode_static_image(format, bytes, IMAGE_DIMENSION).is_some(),
                UploadError::Invalid
            );
        } else if matches!(self.media_type, DOCX | PPTX | XLSX | XLS | ODS) {
            verify_office(self.media_type, bytes).map_err(|_| UploadError::Invalid)?;
        } else if self.parser == TEXT_PARSER_VERSION {
            let text = decode_text(bytes).map_err(|_| UploadError::Invalid)?;
            ensure!(
                !text.chars().any(|c| c.is_control() && !c.is_whitespace()),
                UploadError::Invalid
            );
            if self.media_type == "application/json" {
                serde_json::from_str::<serde::de::IgnoredAny>(&text)
                    .map_err(|_| UploadError::Invalid)?;
            }
        } else {
            ensure!(
                matches!(
                    bytes,
                    [
                        b'%',
                        b'P',
                        b'D',
                        b'F',
                        b'-',
                        b'1' | b'2',
                        b'.',
                        b'0'..=b'9',
                        b'\n' | b'\r',
                        ..
                    ]
                ) && bytes.trim_ascii_end().ends_with(b"%%EOF"),
                UploadError::Invalid
            );
        }
        Ok(())
    }

    pub fn document(
        self,
        id: Uuid,
        asset: Uuid,
        title: String,
        origin: AssetOrigin,
    ) -> NewDocument {
        NewDocument {
            id,
            title,
            kind: if self.media_type.starts_with("image/") {
                "image"
            } else {
                "file"
            }
            .into(),
            caption: None,
            source_uri: None,
            source: DocumentSource::Asset { id: asset, origin },
            parse_status: self.status,
            parser_version: self.parser.into(),
        }
    }
}
