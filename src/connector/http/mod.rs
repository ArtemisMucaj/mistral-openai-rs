//! The OpenAI-compatible HTTP API.

mod chat;
mod error;
mod reasoning;
mod responses;
mod wire;

use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{header, HeaderMap, Uri};
use axum::middleware::{from_fn, from_fn_with_state, Next};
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

/// With an API key, answers whoever sends it. Without one, answers localhost.
pub fn router(relay: Arc<Relay>, api_key: Option<String>) -> Router {
    let api = Api {
        relay,
        history: Arc::default(),
    };
    let routes = Router::new()
        .route("/v1/models", get(models))
        .route("/v1/chat/completions", post(chat::handle))
        .route("/v1/responses", post(responses::handle))
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(api);
    match api_key {
        Some(key) => routes.layer(from_fn_with_state(Arc::<str>::from(key), only_with_key)),
        None => routes.layer(from_fn(only_local)),
    }
}

async fn only_with_key(
    State(key): State<Arc<str>>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    let sent = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"));
    match sent {
        Some((_, sent)) if sent.trim() == &*key => next.run(request).await,
        _ => ApiError::wrong_key().into_response(),
    }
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
        .map(|model| json!({ "id": model.id, "object": "model", "created": 0, "owned_by": model.owner }))
        .collect();
    Ok(Json(json!({ "object": "list", "data": models })))
}
