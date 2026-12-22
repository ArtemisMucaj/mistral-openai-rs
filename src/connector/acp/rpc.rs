//! JSON-RPC connection: matches responses to requests and routes everything
//! about a session to that session's inbox.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{timeout, Instant};

use crate::domain::RelayError;

/// How long the agent may take for anything but a prompt. Starting it takes
/// longest.
const ANSWER_LIMIT: Duration = Duration::from_secs(60);
const SIGNED_OUT: i64 = -32000;
const INVALID_PARAMS: i64 = -32602;
const METHOD_NOT_FOUND: i64 = -32601;
const RATE_LIMITED: i64 = -31001;
const CONTEXT_TOO_LONG: i64 = -31004;
const INVALID_IMAGE: i64 = -31007;
const IMAGES_NOT_SUPPORTED: i64 = -31008;
const PLAN_UPGRADE_NEEDED: i64 = -31012;

type Reply = Result<Value, RelayError>;

/// What a session receives, in the order the agent sent it.
#[derive(Debug)]
pub enum Incoming {
    Update(Value),
    Permission { request_id: Value, params: Value },
    PromptDone(Reply),
}

enum Waiter {
    Caller(oneshot::Sender<Reply>),
    /// Prompt replies share the inbox, so they cannot overtake updates.
    Session(mpsc::UnboundedSender<Incoming>),
}

struct Routes {
    closed: bool,
    /// When the agent last sent anything.
    heard: Instant,
    waiters: HashMap<u64, Waiter>,
    sessions: HashMap<String, mpsc::UnboundedSender<Incoming>>,
}

impl Routes {
    fn new() -> Self {
        Self {
            closed: false,
            heard: Instant::now(),
            waiters: HashMap::new(),
            sessions: HashMap::new(),
        }
    }

    /// Dropping the senders wakes every caller and session with "exited".
    fn close(&mut self) {
        self.closed = true;
        self.waiters.clear();
        self.sessions.clear();
    }
}

pub struct Connection {
    next_id: AtomicU64,
    outgoing: mpsc::UnboundedSender<Value>,
    routes: Arc<Mutex<Routes>>,
    /// Held while a session opens.
    opening: tokio::sync::Mutex<()>,
}

impl Connection {
    pub fn new(
        reader: impl AsyncRead + Send + Unpin + 'static,
        writer: impl AsyncWrite + Send + Unpin + 'static,
    ) -> Self {
        let (outgoing, queue) = mpsc::unbounded_channel();
        let routes = Arc::new(Mutex::new(Routes::new()));
        tokio::spawn(write_lines(writer, queue));
        tokio::spawn(read_lines(
            reader,
            Arc::clone(&routes),
            outgoing.downgrade(),
        ));
        Self {
            next_id: AtomicU64::new(1),
            outgoing,
            routes,
            opening: tokio::sync::Mutex::new(()),
        }
    }

    pub fn is_closed(&self) -> bool {
        lock(&self.routes).closed
    }

    pub async fn call(&self, method: &str, params: Value) -> Reply {
        let (sender, receiver) = oneshot::channel();
        self.request(method, params, Waiter::Caller(sender))?;
        match timeout(ANSWER_LIMIT, receiver).await {
            Ok(reply) => reply.map_err(|_| RelayError::AgentExited)?,
            Err(_) => {
                self.give_up();
                let limit = ANSWER_LIMIT.as_secs();
                Err(RelayError::Agent(format!(
                    "the agent did not answer in {limit} seconds"
                )))
            }
        }
    }

    /// Close the connection if the agent sent nothing at all, so that it is
    /// started again. Otherwise its other sessions may still work.
    fn give_up(&self) {
        let mut routes = lock(&self.routes);
        if routes.heard.elapsed() >= ANSWER_LIMIT {
            routes.close();
        }
    }

    /// Open one session at a time. When several open at once, the agent can
    /// give one session the tool server of another.
    ///
    /// This runs in its own task, so that a caller who leaves does not let the
    /// next session in early. The session nobody waits for is then closed.
    pub async fn open_session(self: &Arc<Self>, params: Value) -> Reply {
        let connection = Arc::clone(self);
        let (sender, receiver) = oneshot::channel();
        tokio::spawn(async move {
            let guard = connection.opening.lock().await;
            if sender.is_closed() {
                return;
            }
            let reply = connection.call("session/new", params).await;
            drop(guard);
            if let Err(Ok(session)) = sender.send(reply) {
                if let Some(session_id) = session["sessionId"].as_str() {
                    connection.abandon(session_id);
                }
            }
        });
        receiver.await.map_err(|_| RelayError::AgentExited)?
    }

    /// Start a prompt whose reply arrives as `Incoming::PromptDone`.
    pub fn prompt(&self, session_id: &str, params: Value) -> Result<(), RelayError> {
        let inbox = lock(&self.routes)
            .sessions
            .get(session_id)
            .cloned()
            .ok_or(RelayError::AgentExited)?;
        self.request("session/prompt", params, Waiter::Session(inbox))
    }

    pub fn open_inbox(&self, session_id: &str) -> mpsc::UnboundedReceiver<Incoming> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let mut routes = lock(&self.routes);
        // On a closed connection the sender is dropped here, so the reader
        // sees the end at once instead of waiting forever.
        if !routes.closed {
            routes.sessions.insert(session_id.to_owned(), sender);
        }
        receiver
    }

    /// Stop whatever the session is doing and forget it, without waiting.
    pub fn abandon(&self, session_id: &str) {
        lock(&self.routes).sessions.remove(session_id);
        let params = json!({ "sessionId": session_id });
        self.send(
            json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": params.clone() }),
        );
        self.close_session(params);
    }

    pub fn respond(&self, request_id: &Value, result: Value) {
        self.send(json!({ "jsonrpc": "2.0", "id": request_id, "result": result }));
    }

    /// The reply has no waiter: nothing depends on it.
    fn close_session(&self, params: Value) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.send(
            json!({ "jsonrpc": "2.0", "id": id, "method": "session/close", "params": params }),
        );
    }

    fn request(&self, method: &str, params: Value, waiter: Waiter) -> Result<(), RelayError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        {
            let mut routes = lock(&self.routes);
            if routes.closed {
                return Err(RelayError::AgentExited);
            }
            routes.waiters.insert(id, waiter);
        }
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        Ok(())
    }

    /// A failed send means the agent is gone, which the reader reports.
    fn send(&self, message: Value) {
        let _ = self.outgoing.send(message);
    }
}

/// Every critical section leaves the maps consistent, so poisoning is ignored.
fn lock(routes: &Mutex<Routes>) -> MutexGuard<'_, Routes> {
    routes.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn write_lines(
    mut writer: impl AsyncWrite + Unpin,
    mut queue: mpsc::UnboundedReceiver<Value>,
) {
    while let Some(message) = queue.recv().await {
        let line = format!("{message}\n");
        let written = async {
            writer.write_all(line.as_bytes()).await?;
            writer.flush().await
        };
        if let Err(error) = written.await {
            tracing::warn!(%error, "could not write to the agent");
            return;
        }
    }
}

async fn read_lines(
    reader: impl AsyncRead + Unpin,
    routes: Arc<Mutex<Routes>>,
    outgoing: mpsc::WeakUnboundedSender<Value>,
) {
    let mut lines = BufReader::new(reader).lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => match serde_json::from_str::<Value>(&line) {
                Ok(message) if !message.is_object() => {
                    tracing::warn!("ignored a line that is not a message");
                }
                Ok(message) => {
                    lock(&routes).heard = Instant::now();
                    dispatch(message, &routes, &outgoing);
                }
                Err(error) => tracing::warn!(%error, "ignored a line that is not JSON"),
            },
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(%error, "could not read from the agent");
                break;
            }
        }
    }
    lock(&routes).close();
}

fn dispatch(
    mut message: Value,
    routes: &Mutex<Routes>,
    outgoing: &mpsc::WeakUnboundedSender<Value>,
) {
    let method = message["method"].as_str().map(str::to_owned);
    let id = message.get("id").cloned();
    let params = message["params"].take();
    match (method, id) {
        (None, Some(id)) => {
            let waiter = id.as_u64().and_then(|id| lock(routes).waiters.remove(&id));
            let reply = match message.get("error") {
                Some(error) => Err(error_from(error)),
                None => Ok(message["result"].take()),
            };
            // A receiver that is gone no longer wants the reply.
            match waiter {
                Some(Waiter::Caller(sender)) => drop(sender.send(reply)),
                Some(Waiter::Session(sender)) => drop(sender.send(Incoming::PromptDone(reply))),
                None => {}
            }
        }
        (Some(method), None) if method == "session/update" => {
            route(routes, params, |mut params| {
                Incoming::Update(params["update"].take())
            });
        }
        (Some(method), Some(id)) => {
            let request_id = id.clone();
            let routed = method == "session/request_permission"
                && route(routes, params, |params| Incoming::Permission {
                    request_id,
                    params,
                });
            if !routed {
                if let Some(outgoing) = outgoing.upgrade() {
                    let error = json!({ "code": METHOD_NOT_FOUND, "message": "not supported" });
                    let _ = outgoing.send(json!({ "jsonrpc": "2.0", "id": id, "error": error }));
                }
            }
        }
        _ => {}
    }
}

fn route(routes: &Mutex<Routes>, params: Value, wrap: impl FnOnce(Value) -> Incoming) -> bool {
    let sender = params["sessionId"]
        .as_str()
        .and_then(|id| lock(routes).sessions.get(id).cloned());
    sender.is_some_and(|sender| sender.send(wrap(params)).is_ok())
}

fn error_from(error: &Value) -> RelayError {
    let message = error["message"]
        .as_str()
        .unwrap_or("unknown error")
        .to_owned();
    match error["code"].as_i64() {
        Some(SIGNED_OUT) => RelayError::SignedOut("run `mistral-openai-rs login vibe`".into()),
        Some(RATE_LIMITED | PLAN_UPGRADE_NEEDED) => RelayError::RateLimited(message),
        Some(CONTEXT_TOO_LONG) => RelayError::ContextTooLong(message),
        Some(INVALID_PARAMS | INVALID_IMAGE | IMAGES_NOT_SUPPORTED) => {
            RelayError::InvalidRequest(message)
        }
        _ => RelayError::Agent(message),
    }
}
