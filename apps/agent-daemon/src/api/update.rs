//! Frozen update status for paired devices, independent of protocol compatibility.

use axum::{Extension, Json, Router, routing::get};

use super::Daemon;
use crate::updates::{Status, Updates};

pub(super) fn routes(updates: Updates) -> Router<Daemon> {
    Router::new()
        .route("/update", get(read))
        .layer(Extension(updates))
}

async fn read(Extension(updates): Extension<Updates>) -> Json<Status> {
    Json(updates.status())
}
