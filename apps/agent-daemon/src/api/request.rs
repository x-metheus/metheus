//! Coded rejections for the daemon's typed request extractors.

use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequest, FromRequestParts, Json, Path, Query, Request};
use axum::http::{StatusCode, request::Parts};
use serde::de::DeserializeOwned;

use super::{ApiError, DaemonProblem};

#[derive(Debug)]
pub(super) struct RequestJson<T>(pub(super) T);

#[derive(Debug)]
pub(super) struct RequestPath<T>(pub(super) T);

#[derive(Debug)]
pub(super) struct RequestQuery<T>(pub(super) T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for RequestJson<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        Json::from_request(request, state)
            .await
            .map(|Json(value)| Self(value))
            .map_err(|error| match error {
                JsonRejection::MissingJsonContentType(_) => ApiError::coded(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    DaemonProblem::RequestJsonContentTypeRequired,
                    "set Content-Type to application/json for this request",
                ),
                error if error.status() == StatusCode::PAYLOAD_TOO_LARGE => ApiError::coded(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    DaemonProblem::RequestBodyTooLarge,
                    "request body exceeds the size limit",
                ),
                error => invalid(error.status(), "expected a valid JSON request body"),
            })
    }
}

impl<S: Send + Sync, T: DeserializeOwned + Send> FromRequestParts<S> for RequestPath<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        Path::from_request_parts(parts, state)
            .await
            .map(|Path(value)| Self(value))
            .map_err(|error| invalid(error.status(), "invalid request path parameters"))
    }
}

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for RequestQuery<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        Query::from_request_parts(parts, state)
            .await
            .map(|Query(value)| Self(value))
            .map_err(|error| invalid(error.status(), "invalid request query parameters"))
    }
}

fn invalid(status: StatusCode, message: &'static str) -> ApiError {
    // Axum's diagnostic text can include raw input, including credentials.
    ApiError::coded(status, DaemonProblem::RequestInvalid, message)
}
