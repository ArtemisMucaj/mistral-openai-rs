//! `POST /v1/chat/completions`.

mod answer;
mod reasoning;
mod request;

use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;

use super::error::ApiError;
use super::Api;
use answer::Header;
use request::ChatRequest;

pub async fn handle(
    State(Api { relay, .. }): State<Api>,
    body: Result<Json<ChatRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(request) = body?;
    let header = Header::new(request.model.as_deref());
    let stream = request.stream;
    let include_usage = request.wants_usage();
    let conversation = request.into_conversation()?;
    let turn = relay.open(&conversation).await?;
    // It may hold large images, and the answer can take minutes.
    drop(conversation);
    if stream {
        Ok(answer::stream(turn, header, include_usage)
            .await?
            .into_response())
    } else {
        Ok(answer::buffer(turn, &header).await?.into_response())
    }
}
