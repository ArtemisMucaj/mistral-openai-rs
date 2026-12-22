//! The OpenAI-compatible HTTP API.

mod chat;
mod error;
mod responses;
mod wire;

use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{header, HeaderMap, Uri};
use axum::middleware::{from_fn, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::application::Relay;
use error::ApiError;
use responses::History;

/// Room for a few inline images.
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone)]
struct Api {
    relay: Arc<Relay>,
    history: Arc<History>,
}

pub fn router(relay: Arc<Relay>) -> Router {
    let api = Api {
        relay,
        history: Arc::default(),
    };
    Router::new()
        .route("/v1/models", get(models))
        .route("/v1/chat/completions", post(chat::handle))
        .route("/v1/responses", post(responses::handle))
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(from_fn(only_local))
        .with_state(api)
}

/// Refuse requests addressed to another host name. Without this, a web page
/// could reach the server by pointing its own domain at 127.0.0.1.
async fn only_local(headers: HeaderMap, request: Request, next: Next) -> Response {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<axum::http::uri::Authority>().ok());
    match host {
        Some(host) if matches!(host.host(), "localhost" | "127.0.0.1" | "[::1]") => {
            next.run(request).await
        }
        _ => ApiError::forbidden("this server only answers to localhost").into_response(),
    }
}

async fn not_found(uri: Uri) -> ApiError {
    ApiError::not_found(format!("no such endpoint: {}", uri.path()))
}

async fn models(State(api): State<Api>) -> Result<Json<Value>, ApiError> {
    let models: Vec<Value> = api
        .relay
        .models()
        .await?
        .into_iter()
        .map(|model| json!({ "id": model.id, "object": "model", "created": 0, "owned_by": "mistralai" }))
        .collect();
    Ok(Json(json!({ "object": "list", "data": models })))
}
