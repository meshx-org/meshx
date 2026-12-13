//! Error type — maps `store::StoreError` to HTTP status codes.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;
use utoipa::ToSchema;

use crate::store;

#[derive(Debug, Serialize, ToSchema)]
pub struct ErrorBody {
    pub error: String,
    pub kind: String,
}

#[derive(Debug)]
pub enum ApiError {
    Store(store::StoreError),
    NotFound(&'static str),
    /// The request body is well-formed JSON but not a valid install.
    Invalid(String),
    /// The write collides with a row that belongs to something else.
    Conflict(String),
    /// An install request without the deployer's token.
    Unauthorized,
}

impl ApiError {
    pub fn not_found(msg: &'static str) -> Self {
        Self::NotFound(msg)
    }

    pub fn invalid(msg: impl Into<String>) -> Self {
        Self::Invalid(msg.into())
    }

    pub fn conflict(msg: impl Into<String>) -> Self {
        Self::Conflict(msg.into())
    }
}

impl From<store::StoreError> for ApiError {
    fn from(e: store::StoreError) -> Self {
        Self::Store(e)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            ApiError::Store(ref e) => {
                let (status, kind) = status_of(e);
                (
                    status,
                    Json(ErrorBody {
                        error: message_of(e),
                        kind: kind.to_string(),
                    }),
                )
                    .into_response()
            }
            ApiError::NotFound(msg) => (
                StatusCode::NOT_FOUND,
                Json(ErrorBody {
                    error: msg.to_string(),
                    kind: "not-found".to_string(),
                }),
            )
                .into_response(),
            ApiError::Invalid(msg) => (
                StatusCode::BAD_REQUEST,
                Json(ErrorBody {
                    error: msg,
                    kind: "invalid".to_string(),
                }),
            )
                .into_response(),
            ApiError::Conflict(msg) => (
                StatusCode::CONFLICT,
                Json(ErrorBody {
                    error: msg,
                    kind: "conflict".to_string(),
                }),
            )
                .into_response(),
            ApiError::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                Json(ErrorBody {
                    error: "install routes need the deployer's token".to_string(),
                    kind: "unauthorized".to_string(),
                }),
            )
                .into_response(),
        }
    }
}

fn status_of(e: &store::StoreError) -> (StatusCode, &'static str) {
    use store::StoreError as E;
    match e {
        E::NotClaimed(_) => (StatusCode::FORBIDDEN, "not-claimed"),
        E::NotIndexed(_) => (StatusCode::BAD_REQUEST, "not-indexed"),
        E::ReadOnly(_) => (StatusCode::FORBIDDEN, "read-only"),
        E::SchemaPending => (StatusCode::SERVICE_UNAVAILABLE, "schema-pending"),
        E::Conflict(_) => (StatusCode::CONFLICT, "conflict"),
        E::Unsatisfiable(_) => (StatusCode::CONFLICT, "unsatisfiable"),
        E::LimitExceeded(_) => (StatusCode::BAD_REQUEST, "limit-exceeded"),
        E::NotFound(_) => (StatusCode::NOT_FOUND, "not-found"),
        E::Forbidden(_) => (StatusCode::FORBIDDEN, "forbidden"),
        E::Timeout(_) => (StatusCode::GATEWAY_TIMEOUT, "timeout"),
        E::Throttled(_) => (StatusCode::TOO_MANY_REQUESTS, "throttled"),
        E::Unavailable(_) => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
        E::Backend(_) => (StatusCode::BAD_GATEWAY, "backend"),
    }
}

fn message_of(e: &store::StoreError) -> String {
    use store::StoreError as E;
    match e {
        E::SchemaPending => "the claim is not satisfied yet".to_string(),
        E::NotClaimed(m)
        | E::NotIndexed(m)
        | E::ReadOnly(m)
        | E::Conflict(m)
        | E::Unsatisfiable(m)
        | E::LimitExceeded(m)
        | E::NotFound(m)
        | E::Forbidden(m)
        | E::Timeout(m)
        | E::Throttled(m)
        | E::Unavailable(m)
        | E::Backend(m) => m.clone(),
    }
}
