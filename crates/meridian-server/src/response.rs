//! Unified REST API success envelope and `RequestId` extractor (`DOC-04` §1.1).

use std::convert::Infallible;

use axum::Json;
use axum::extract::FromRequestParts;
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use tower_http::request_id::{MakeRequestId, RequestId as HttpRequestId};
use uuid::Uuid;

/// Generator producing `req_<uuidv7>` identifiers for every incoming request.
#[derive(Clone, Default)]
pub struct MeridianRequestIdMaker;

impl MakeRequestId for MeridianRequestIdMaker {
    fn make_request_id<B>(&mut self, _request: &axum::http::Request<B>) -> Option<HttpRequestId> {
        let id = format!("req_{}", Uuid::now_v7());
        axum::http::HeaderValue::from_str(&id)
            .ok()
            .map(HttpRequestId::new)
    }
}

/// Extracted request identifier propagated from `SetRequestIdLayer` into handlers and responses.
#[derive(Debug, Clone)]
pub struct RequestId(pub String);

impl<S> FromRequestParts<S> for RequestId
where
    S: Send + Sync,
{
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let value = parts
            .extensions
            .get::<HttpRequestId>()
            .and_then(|id| id.header_value().to_str().ok())
            .map_or_else(|| format!("req_{}", Uuid::now_v7()), str::to_owned);
        Ok(Self(value))
    }
}

/// Standard `DOC-04` JSON response envelope `{ data, request_id }`.
#[derive(Debug, Serialize)]
pub struct ApiEnvelope<T: Serialize> {
    pub data: T,
    pub request_id: String,
}

/// Convenience responder returning HTTP 200 (or custom status) wrapped in [`ApiEnvelope`].
pub struct ApiSuccess<T: Serialize> {
    status: StatusCode,
    data: T,
    request_id: String,
}

impl<T: Serialize> ApiSuccess<T> {
    /// Creates an HTTP 200 OK enveloped response.
    #[must_use]
    pub fn ok(data: T, request_id: impl Into<String>) -> Self {
        Self {
            status: StatusCode::OK,
            data,
            request_id: request_id.into(),
        }
    }

    /// Creates an HTTP 201 Created enveloped response.
    #[must_use]
    pub fn created(data: T, request_id: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CREATED,
            data,
            request_id: request_id.into(),
        }
    }
}

impl<T: Serialize> IntoResponse for ApiSuccess<T> {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ApiEnvelope {
                data: self.data,
                request_id: self.request_id,
            }),
        )
            .into_response()
    }
}
