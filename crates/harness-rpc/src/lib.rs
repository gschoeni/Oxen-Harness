//! Local stdio agent interfaces. The dispatcher owns admission, permission IDs
//! and sequencing. A single FIFO carries host events and completion together.
mod events;
mod mcp;
mod session;
mod transport;
mod wire;

use anyhow::{anyhow, Context, Result};
use harness_agent::TurnStop;
use harness_host::{EventSink, RunResult, RunStop};
use harness_protocol::{ApprovalAnswer, ProtocolEvent, SessionInfo};
use harness_store::HistoryStore;
use serde_json::{json, Value};
use session::Chat;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::mpsc, task::JoinSet};
use tokio_util::sync::CancellationToken;
use transport::Pipes;
use wire::{Input, Request};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Acp,
    Native,
}

/// Print what this build offers a client, as JSON.
pub fn print_capabilities() -> Result<()> {
    use std::io::Write;
    writeln!(
        std::io::stdout().lock(),
        "{}",
        serde_json::to_string_pretty(&Mode::capabilities())?
    )?;
    Ok(())
}

pub fn print_paseo_config() -> Result<()> {
    let exe = std::env::current_exe().context("locating oxen-harness")?;
    let value = json!({"agents":{"providers":{"oxen":{"extends":"acp","label":"Oxen Harness","command":[exe,"acp"]}}}});
    use std::io::Write;
    writeln!(
        std::io::stdout().lock(),
        "{}",
        serde_json::to_string_pretty(&value)?
    )?;
    Ok(())
}

enum Signal {
    Event(Box<ProtocolEvent>),
    Opened(
        Value,
        Option<String>,
        Result<Box<(Chat, SessionInfo)>, String>,
    ),
    Done(String, Result<RunResult, String>),
}

#[derive(Clone)]
struct Sink {
    tx: mpsc::Sender<Signal>,
    overflow: CancellationToken,
}
impl Sink {
    async fn complete(&self, signal: Signal) {
        // Shutdown closes the receiver before joining the remaining workers.
        if self.tx.send(signal).await.is_err() {
            self.overflow.cancel();
        }
    }
}
impl EventSink for Sink {
    fn emit(&self, event: ProtocolEvent) {
        if self.tx.try_send(Signal::Event(Box::new(event))).is_err() {
            self.overflow.cancel();
        }
    }
}

struct Run {
    request: Value,
    number: u64,
    token: CancellationToken,
    streamed: bool,
    /// The chat's spend when the prompt was admitted, to report what it cost.
    spent_before: Vec<harness_store::ModelUsage>,
}

struct Connection {
    mode: Mode,
    pipes: Pipes,
    sink: Sink,
    model: Option<String>,
    store: Arc<HistoryStore>,
    ready: bool,
    chats: HashMap<String, Chat>,
    jobs: JoinSet<()>,
    loading: HashSet<String>,
    pending: HashSet<Value>,
    /// Reverse permission requests by key: the session, the host's approval
    /// ID and the decisions that request offered.
    permissions: HashMap<String, (String, String, Vec<&'static str>)>,
    next_run: u64,
    sequence: u64,
}

pub async fn serve(mode: Mode, model: Option<String>) -> Result<()> {
    let (tx, mut rx) = mpsc::channel(512);
    let store = Arc::new(HistoryStore::open(harness_config::paths::history_db()?)?);
    let mut conn = Connection {
        mode,
        model,
        store,
        pipes: Pipes::open()?,
        ready: false,
        chats: HashMap::new(),
        jobs: JoinSet::new(),
        sink: Sink {
            tx,
            overflow: CancellationToken::new(),
        },
        loading: HashSet::new(),
        pending: HashSet::new(),
        permissions: HashMap::new(),
        next_run: 1,
        sequence: 0,
    };
    let status = tokio::select! {
        result = conn.drive(&mut rx) => result,
        signal = shutdown_signal() => signal,
    };
    for (sid, chat) in &conn.chats {
        chat.cancel(sid).await;
    }
    rx.close();
    if tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(result) = conn.jobs.join_next().await {
            if let Err(e) = result {
                eprintln!("RPC worker on shutdown: {e}");
            }
        }
    })
    .await
    .is_err()
    {
        conn.jobs.shutdown().await;
    }
    for (sid, chat) in &conn.chats {
        chat.cleanup(sid).await;
    }
    status?;
    conn.pipes.finish().await
}

async fn shutdown_signal() -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate())?;
        let mut hup = signal(SignalKind::hangup())?;
        tokio::select! {
            _ = term.recv() => {},
            _ = hup.recv() => {},
            r = tokio::signal::ctrl_c() => r?,
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}

impl Connection {
    async fn drive(&mut self, rx: &mut mpsc::Receiver<Signal>) -> Result<()> {
        loop {
            tokio::select! {
                _ = self.sink.overflow.cancelled() => {
                    return Err(anyhow!("RPC client fell behind, event queue full"));
                }
                result = &mut self.pipes.closed => {
                    result.context("RPC writer exited")?.context("writing RPC output")?;
                    return Err(anyhow!("RPC output closed"));
                }
                Some(done) = self.jobs.join_next() => done.context("RPC worker failed")?,
                Some(signal) = rx.recv() => self.handle(signal).await?,
                frame = self.pipes.input.recv() => {
                    let Some(frame) = frame else { return Ok(()) };
                    self.receive(frame.context("reading RPC input")?).await?;
                }
            }
        }
    }

    async fn receive(&mut self, frame: Option<Value>) -> Result<()> {
        match self.mode.decode(frame) {
            Err(reply) => self.pipes.send(reply).await,
            Ok(Input::Command(req)) => self.dispatch(req).await,
            Ok(Input::Ignore) => Ok(()),
            Ok(Input::Permission { key, choice }) => {
                if let Some((session, id, offered)) = self.permissions.remove(&key) {
                    if let Some(chat) = self.chats.get(&session) {
                        // Only an option this request offered grants anything.
                        let decision = choice
                            .as_deref()
                            .and_then(|c| offered.iter().find(|o| **o == c))
                            .copied()
                            .unwrap_or("deny");
                        chat.service.answer_approval(
                            &id,
                            ApprovalAnswer {
                                decision: decision.into(),
                                message: None,
                            },
                        );
                    }
                }
                Ok(())
            }
        }
    }

    async fn dispatch(&mut self, request: Request) -> Result<()> {
        let Request { id, method, params } = request;
        let notification = id.is_null();
        let result = if !notification && self.pending.contains(&id) {
            Err((-32600, "request ID already pending".into()))
        } else if method == "initialize" {
            if self.ready {
                Err((-32600, "already initialized".into()))
            } else if self.mode == Mode::Acp && !params["protocolVersion"].is_u64() {
                Err((-32602, "missing protocolVersion".into()))
            } else {
                self.ready = true;
                Ok(Some(self.mode.hello()))
            }
        } else if !self.ready {
            Err((-32002, "initialize first".into()))
        } else {
            match method.as_str() {
                m if self.mode == Mode::Acp && !m.starts_with("session/") => {
                    Err((-32601, "unknown method".into()))
                }
                "session/new" | "session/load" => self
                    .open(&id, method == "session/load", params)
                    .map(|()| None)
                    .map_err(|e| (-32602, e)),
                "session/list" => session::list(&self.store, &params)
                    .map(Some)
                    .map_err(|e| (-32602, e)),
                // Answered from the history database, for any chat, open or not.
                "read" => session::read(&self.store, &params)
                    .map(Some)
                    .map_err(|e| (-32602, e)),
                "usage" => params["sessionId"]
                    .as_str()
                    .ok_or_else(|| "missing session ID".to_string())
                    .and_then(|sid| session::usage(&self.store, sid))
                    .map(|usage| Some(json!({"usage":usage})))
                    .map_err(|e| (-32602, e)),
                "session/prompt"
                | "session/cancel"
                | "session/close"
                | "session/set_config_option"
                | "state"
                | "messages"
                | "interject"
                | "answer_question"
                | "answer_approval" => self
                    .command(&id, &method, &params)
                    .await
                    .map_err(|e| (-32602, e)),
                _ => Err((-32601, "unknown method".into())),
            }
        };
        if notification {
            return Ok(());
        }
        let response = match result {
            Ok(Some(v)) => self.mode.reply(&id, v),
            Ok(None) => {
                self.pending.insert(id);
                return Ok(());
            }
            Err((code, msg)) => self.mode.error(&id, code, &msg),
        };
        self.pipes.send(response).await
    }

    fn open(&mut self, id: &Value, load: bool, params: Value) -> Result<(), String> {
        if self.chats.len() + self.pending.len() >= 128 {
            return Err("close unused sessions first".into());
        }
        let resume = if load {
            let sid = params["sessionId"]
                .as_str()
                .ok_or("missing session ID")?
                .to_string();
            if self.chats.contains_key(&sid) || !self.loading.insert(sid.clone()) {
                return Err("session already open".into());
            }
            Some(sid)
        } else {
            None
        };
        let (mode, store, sink, model, id) = (
            self.mode,
            self.store.clone(),
            self.sink.clone(),
            self.model.clone(),
            id.clone(),
        );
        self.jobs.spawn(async move {
            let result = Chat::open(mode, store, sink.clone(), params, resume.clone(), model).await;
            sink.complete(Signal::Opened(id, resume, result.map(Box::new)))
                .await;
        });
        Ok(())
    }

    async fn command(
        &mut self,
        id: &Value,
        method: &str,
        params: &Value,
    ) -> Result<Option<Value>, String> {
        let sid = params["sessionId"].as_str().ok_or("missing session ID")?;
        let chat = self
            .chats
            .get_mut(sid)
            .ok_or("session is not open on this connection")?;
        let service = &chat.service;
        let result = match method {
            "session/cancel" => {
                let active = chat.run.is_some();
                chat.cancel(sid).await;
                self.permissions.retain(|_, (s, _, _)| s != sid);
                json!({"active":active})
            }
            "state" => {
                json!({
                    "info": service.session_info().await?,
                    "running": chat.run.is_some(),
                    "run": chat.run.as_ref().map(|r| r.number),
                    "pending": service.pending_for(sid),
                    "models": harness_runtime::models::catalog(),
                })
            }
            "messages" => json!({"messages":service.session_messages(sid)?}),
            "interject" => {
                let text = params["text"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("missing text")?;
                let accepted = chat.run.as_ref().is_some_and(|r| !r.token.is_cancelled())
                    && service.interject(sid, text).await;
                json!({"accepted":accepted})
            }
            "answer_question" | "answer_approval"
                if !chat
                    .run
                    .as_ref()
                    .is_some_and(|r| !r.token.is_cancelled() && params["run"] == r.number) =>
            {
                json!({"accepted":false})
            }
            "answer_question" => {
                let key = params["request"].as_str().ok_or("missing request")?;
                let answers: Vec<harness_protocol::QuestionAnswer> =
                    serde_json::from_value(params["answers"].clone())
                        .map_err(|_| "invalid answers")?;
                let accepted = service.pending_questions.deliver(
                    key,
                    answers
                        .into_iter()
                        .map(harness_host::translate::question_answer)
                        .collect(),
                );
                json!({"accepted":accepted})
            }
            "answer_approval" => {
                let key = params["request"].as_str().ok_or("missing request")?;
                let answer: ApprovalAnswer =
                    serde_json::from_value(params.clone()).map_err(|_| "invalid decision")?;
                let pending = service.pending_approvals.pending_for(sid);
                let Some(request) = pending
                    .iter()
                    .find(|e| matches!(e, ProtocolEvent::ApprovalRequest { id, .. } if id == key))
                else {
                    return Ok(Some(json!({"accepted":false})));
                };
                let offered = events::offered(request);
                if !offered.contains(&answer.decision.as_str()) {
                    return Err(format!("this request takes {}", offered.join(", ")));
                }
                json!({"accepted":service.pending_approvals.deliver(key,answer)})
            }
            _ if chat.run.is_some() => return Err("session busy".into()),
            "session/close" => {
                chat.cleanup(sid).await;
                self.chats.remove(sid);
                json!({})
            }
            "session/set_config_option" => {
                let model = if self.mode == Mode::Native {
                    params["model"].as_str()
                } else if params["configId"] == "model" {
                    params["value"].as_str()
                } else {
                    None
                };
                let model = model.ok_or("expected a model selection")?;
                let info = service.session_info().await?;
                let info = if model == info.model {
                    info
                } else if harness_runtime::models::catalog()
                    .iter()
                    .any(|m| m.id == model)
                {
                    service.set_session_model(sid, model).await?
                } else {
                    return Err("model is not in the Oxen catalog".into());
                };
                if self.mode == Mode::Native {
                    json!(info)
                } else {
                    json!({"configOptions":session::options(&info)})
                }
            }
            "session/prompt" => {
                let (prompt, attachments) = self.mode.prompt(params)?;
                let number = self.next_run;
                self.next_run += 1;
                let token = CancellationToken::new();
                chat.run = Some(Run {
                    request: id.clone(),
                    number,
                    token: token.clone(),
                    streamed: false,
                    // Spend is a courtesy: a ledger that cannot be read costs the report, not the run.
                    spent_before: session::usage(&self.store, sid).unwrap_or_default(),
                });
                let (service, sid, sink) = (service.clone(), sid.to_owned(), self.sink.clone());
                self.jobs.spawn(async move {
                    let result = service
                        .run_controlled_with(&sid, prompt, attachments, &token)
                        .await;
                    sink.complete(Signal::Done(sid, result)).await;
                });
                if self.mode == Mode::Acp {
                    return Ok(None);
                }
                json!({"run":number})
            }
            _ => return Err("unknown command".into()),
        };
        Ok(Some(result))
    }

    async fn handle(&mut self, signal: Signal) -> Result<()> {
        let response = match signal {
            Signal::Opened(id, resume, result) => {
                self.pending.remove(&id);
                if let Some(sid) = &resume {
                    self.loading.remove(sid);
                }
                let (chat, info) = match result {
                    Ok(value) => *value,
                    Err(e) => return self.pipes.send(self.mode.error(&id, -32000, &e)).await,
                };
                let sid = &info.session_id;
                if resume.is_some() && self.mode == Mode::Acp {
                    let history = match self.store.stored_messages_after(sid, -1) {
                        Ok(messages) => messages,
                        Err(e) => {
                            return self
                                .pipes
                                .send(self.mode.error(
                                    &id,
                                    -32000,
                                    &format!("loading history: {e}"),
                                ))
                                .await
                        }
                    };
                    for row in history.into_iter().filter(|m| !m.synthetic) {
                        for update in events::replay(&row.message) {
                            self.pipes.send(events::update(sid, update)).await?;
                        }
                    }
                }
                self.chats.insert(sid.clone(), chat);
                let result = if self.mode == Mode::Native {
                    json!(info)
                } else {
                    json!({"sessionId":sid,"configOptions":session::options(&info)})
                };
                self.mode.reply(&id, result)
            }
            Signal::Event(event) => {
                let Some(sid) = event.session() else {
                    return Ok(());
                };
                let Some(chat) = self.chats.get_mut(sid) else {
                    return Ok(());
                };
                self.sequence += 1;
                if self.mode == Mode::Native {
                    let protocol_event = &*event;
                    let mut event = serde_json::to_value(protocol_event)?;
                    if event["type"] == "agent.retry" {
                        event["detail"] = Value::Null;
                    }
                    // What `answer_approval` will take for this request.
                    if event["type"] == "agent.approval_request" {
                        event["decisions"] = json!(events::offered(protocol_event));
                    }
                    json!({"type":"event","seq":self.sequence,"session":sid,"run":chat.run.as_ref().map(|r|r.number),"event":event})
                } else {
                    let Some(run) = chat.run.as_mut() else {
                        return Ok(());
                    };
                    if let ProtocolEvent::ApprovalRequest {
                        id,
                        call_id,
                        tool,
                        command,
                        reasons,
                        grant_label,
                        ..
                    } = &*event
                    {
                        if run.token.is_cancelled() {
                            chat.service.pending_approvals.forget(id);
                            return Ok(());
                        }
                        let key = format!("approval-{}", self.sequence);
                        let offered = events::offered(&event);
                        let request = events::permission(
                            sid,
                            &key,
                            &events::Permission {
                                call: call_id.as_deref().unwrap_or(&key),
                                tool,
                                command,
                                reasons,
                                grant: grant_label,
                                offered: &offered,
                            },
                        );
                        self.permissions
                            .insert(key, (sid.to_owned(), id.clone(), offered));
                        request
                    } else {
                        let Some(update) = events::live(&event, &mut run.streamed) else {
                            return Ok(());
                        };
                        events::update(sid, update)
                    }
                }
            }
            Signal::Done(sid, result) => {
                self.permissions.retain(|_, (s, _, _)| s != &sid);
                let run = self
                    .chats
                    .get_mut(&sid)
                    .and_then(|c| c.run.take())
                    .context("completion without an active prompt")?;
                let outcome = stop_reason(&run, &result);
                let usage = session::usage(&self.store, &sid)
                    .map(|now| session::spent(&run.spent_before, &now))
                    .unwrap_or_default();
                if self.mode == Mode::Acp {
                    self.pending.remove(&run.request);
                    match outcome {
                        Ok(reason) => self.mode.reply(
                            &run.request,
                            json!({"stopReason":reason,"_meta":{"oxen":{"usage":usage}}}),
                        ),
                        Err(e) => self.mode.error(&run.request, -32000, e),
                    }
                } else {
                    self.sequence += 1;
                    json!({"type":"run.settled","session":sid,"run":run.number,"seq":self.sequence,
                        "stopReason":outcome.unwrap_or("error"),"error":outcome.err(),
                        "text":result.as_ref().ok().map(|r|&r.text),"usage":usage})
                }
            }
        };
        self.pipes.send(response).await
    }
}

fn stop_reason<'a>(
    run: &Run,
    result: &'a Result<RunResult, String>,
) -> Result<&'static str, &'a str> {
    if run.token.is_cancelled() {
        return Ok("cancelled");
    }
    match result.as_ref().map_err(String::as_str)?.stop {
        None => Ok("end_turn"),
        Some(RunStop::OutputLimit) => Ok("max_tokens"),
        Some(RunStop::Guard(TurnStop::RoundBudget(_))) => Ok("max_turn_requests"),
        Some(RunStop::Guard(TurnStop::TreeBudget | TurnStop::SessionBudget)) => {
            Err("session or tree budget exhausted")
        }
        Some(RunStop::Guard(TurnStop::ToolLoop)) => Err("stopped a repeated tool loop"),
    }
}
