//! `POST /v1/responses`.

mod answer;
mod history;
mod request;

use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::response::sse::{Event as Frame, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::Stream;
use serde_json::Value;

use super::error::ApiError;
use super::Api;
use crate::application::{Relay, Turn};
use crate::domain::{Event, RelayError};
use answer::Answer;
use history::Blocks;
pub use history::History;
use request::ResponsesRequest;

pub async fn handle(
    State(Api { relay, history }): State<Api>,
    body: Result<Json<ResponsesRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(request) = body?;
    let answer = Answer::new(&request);
    let stream = request.stream;
    let store = request.store.unwrap_or(true);
    let mut past = match &request.previous_response_id {
        Some(id) => history
            .get(id)
            .ok_or_else(|| ApiError::unknown_response(id))?,
        None => Vec::new(),
    };
    let (conversation, input) = request.into_conversation(&past)?;
    past.push(Arc::new(input));
    let turn = relay.open(&conversation).await?;
    let exchange = Exchange {
        relay,
        turn: Some(turn),
        answer,
        record: store.then_some((history, past)),
    };
    if stream {
        Ok(exchange.stream().await?.into_response())
    } else {
        Ok(exchange.buffer().await?.into_response())
    }
}

struct Exchange {
    relay: Arc<Relay>,
    /// Gone once the answer is complete.
    turn: Option<Box<dyn Turn>>,
    answer: Answer,
    /// Where to keep the conversation, and its messages so far.
    record: Option<(Arc<History>, Blocks)>,
}

impl Exchange {
    /// The next wire events, or `None` once the answer is complete.
    async fn advance(&mut self) -> Result<Option<Vec<Value>>, RelayError> {
        let Some(turn) = &mut self.turn else {
            return Ok(None);
        };
        let event = turn.next().await?;
        let call_ids: Option<Vec<String>> = match &event {
            Event::ToolCalls {
                calls,
                paused: true,
                ..
            } => Some(calls.iter().map(|call| call.id.clone()).collect()),
            _ => None,
        };
        let complete = matches!(event, Event::ToolCalls { .. } | Event::Finished { .. });
        let frames = self.answer.push(event);
        if complete {
            // Both before the client hears of it: it may continue at once.
            if let Some((history, mut messages)) = self.record.take() {
                messages.push(Arc::new(vec![self.answer.message()]));
                history.insert(self.answer.id().to_owned(), messages);
            }
            if let (Some(turn), Some(call_ids)) = (self.turn.take(), call_ids) {
                self.relay.suspend(turn, call_ids);
            }
        }
        Ok(Some(frames))
    }

    async fn buffer(mut self) -> Result<Json<Value>, ApiError> {
        while self.advance().await?.is_some() {}
        Ok(Json(self.answer.into_body()))
    }

    /// Waits for the first event before answering, so that an early failure
    /// such as a rate limit still gets its own HTTP status.
    async fn stream(
        mut self,
    ) -> Result<Sse<impl Stream<Item = Result<Frame, Infallible>>>, ApiError> {
        let mut frames = self.answer.start();
        frames.extend(self.advance().await?.unwrap_or_default());
        let stream = async_stream::stream! {
            loop {
                for frame in frames {
                    let name = frame["type"].as_str().unwrap_or_default();
                    yield Ok(Frame::default().event(name).data(frame.to_string()));
                }
                frames = match self.advance().await {
                    Ok(Some(next)) => next,
                    Ok(None) => break,
                    Err(error) => {
                        tracing::warn!(%error, "the answer was cut short");
                        self.turn = None;
                        self.answer.fail(&ApiError::from(error))
                    }
                };
            }
        };
        Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
    }
}
