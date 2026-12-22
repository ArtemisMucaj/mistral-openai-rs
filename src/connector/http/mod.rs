//! The OpenAI-compatible HTTP API.

mod answer;
mod error;
mod request;

use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{header, HeaderMap, Uri};
use axum::middleware::{from_fn, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::application::Relay;
use answer::Header;
use error::ApiError;
use request::ChatRequest;

/// Room for a few inline images.
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

pub fn router(relay: Arc<Relay>) -> Router {
    Router::new()
        .route("/v1/models", get(models))
        .route("/v1/chat/completions", post(chat))
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(from_fn(only_local))
        .with_state(relay)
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

async fn models(State(relay): State<Arc<Relay>>) -> Result<Json<Value>, ApiError> {
    let models: Vec<Value> = relay
        .models()
        .await?
        .into_iter()
        .map(|model| json!({ "id": model.id, "object": "model", "created": 0, "owned_by": "mistralai" }))
        .collect();
    Ok(Json(json!({ "object": "list", "data": models })))
}

async fn chat(
    State(relay): State<Arc<Relay>>,
    body: Result<Json<ChatRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(request) = body?;
    let header = Header::new(request.model.as_deref());
    let stream = request.stream;
    let include_usage = request.wants_usage();
    let conversation = request.into_conversation()?;
    let turn = relay.open(&conversation).await?;
    if stream {
        Ok(answer::stream(relay, turn, header, include_usage)
            .await?
            .into_response())
    } else {
        Ok(answer::buffer(&relay, turn, &header).await?.into_response())
    }
}
