//! Diagnostics only. Never route renderer errors through message admission.

use axum::http::StatusCode;
use serde::Deserialize;
use uuid::Uuid;

use super::{ApiError, DaemonProblem, RequestJson, RequestPath};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Report {
    version: String,
    error: RendererError,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RendererError {
    surface_id: Uuid,
    code: String,
    message: String,
}

pub(super) async fn report(
    RequestPath(bot): RequestPath<Uuid>,
    RequestJson(report): RequestJson<Report>,
) -> Result<StatusCode, ApiError> {
    let error = report.error;
    // Only accept the client's fixed A2UI envelope. Never log submitted text,
    // renderer exception details, data model values, or validation paths.
    if report.version != "1.0"
        || error.code != "RENDER_FAILED"
        || error.message != "Unable to render Bot Card."
    {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            DaemonProblem::RequestInvalid,
            "expected a Bot Card render failure report",
        ));
    }
    tracing::error!(
        error_code = "bot_card_render_failed",
        %bot,
        surface_id = %error.surface_id,
        "Client could not render a Bot Card"
    );
    Ok(StatusCode::NO_CONTENT)
}
