//! Translation from in-process types (`harness_agent::AgentEvent`,
//! `harness_permissions`, `harness_preview`, `harness_tools`) onto the
//! transport-neutral `harness_protocol` shapes — the single place the two
//! vocabularies meet, so hosts can't drift on the wire format.

use harness_agent::fleet::FleetEvent;
use harness_agent::AgentEvent;
use harness_protocol::ProtocolEvent;

/// One agent event as its protocol shape, tagged with its session.
///
/// `context_window` fills in the usage event (the core reports fill, the wire
/// reports fill *and* capacity). Returns `None` for events with no wire
/// representation (a non-canvas `ToolPending` — the UI reacts to `ToolStart`).
/// Token events translate too; hosts that batch tokens intercept them before
/// calling this.
pub fn agent_event(
    session: &str,
    context_window: usize,
    event: &AgentEvent,
) -> Option<ProtocolEvent> {
    let session = session.to_string();
    Some(match event {
        AgentEvent::Token(token) => ProtocolEvent::Token {
            session,
            token: token.clone(),
        },
        // The model started writing a canvas; the panel opens in a "writing"
        // state while content streams in as tool-delta events.
        AgentEvent::ToolPending { name, .. } if name == harness_tools::CANVAS_TOOL => {
            ProtocolEvent::CanvasWriting { session }
        }
        AgentEvent::ToolPending { .. } | AgentEvent::Reasoning(_) => return None,
        AgentEvent::ToolDelta { name, delta, .. } => ProtocolEvent::ToolDelta {
            session,
            name: name.clone(),
            delta: delta.clone(),
        },
        AgentEvent::ToolProgress {
            call_id,
            name,
            chunk,
        } => ProtocolEvent::ToolProgress {
            session,
            call_id: call_id.clone(),
            name: name.clone(),
            chunk: chunk.clone(),
        },
        AgentEvent::ToolStart {
            call_id,
            name,
            arguments,
        } => ProtocolEvent::Tool {
            session,
            call_id: call_id.clone(),
            phase: harness_protocol::ToolPhase::Start,
            failed: false,
            name: name.clone(),
            detail: arguments.clone(),
        },
        AgentEvent::ToolEnd {
            failed,
            call_id,
            name,
            result,
        } => ProtocolEvent::Tool {
            session,
            call_id: call_id.clone(),
            phase: harness_protocol::ToolPhase::End,
            failed: *failed,
            name: name.clone(),
            detail: result.clone(),
        },
        AgentEvent::Usage {
            tokens_used,
            context_tokens,
            prompt_tokens_used,
            completion_tokens_used,
        } => ProtocolEvent::Usage {
            session,
            tokens_used: *tokens_used,
            context_tokens: *context_tokens,
            context_window,
            prompt_tokens_used: *prompt_tokens_used,
            completion_tokens_used: *completion_tokens_used,
        },
        AgentEvent::Throughput(reading) => ProtocolEvent::Throughput {
            session,
            model: reading.model.clone(),
            output_tokens: reading.output_tokens,
            tokens_per_sec: reading.tokens_per_sec(),
            overall: reading.rate_is_overall(),
            decode_ms: reading.decode_ms,
            ttft_ms: reading.ttft_ms,
            exact: reading.exact,
            done: reading.done,
        },
        AgentEvent::Nudged { reason } => ProtocolEvent::Notice {
            session,
            kind: "nudge".into(),
            text: format!("nudged the model: {reason}"),
        },
        AgentEvent::ImageAttached { path } => ProtocolEvent::Notice {
            session,
            kind: "image".into(),
            text: format!("image attached: {path}"),
        },
        AgentEvent::Interjected { text } => ProtocolEvent::Interjected {
            session,
            text: text.clone(),
        },
        AgentEvent::AsideDelivered { kind, title } => ProtocolEvent::Notice {
            session,
            kind: kind.clone(),
            text: format!("{title} — delivered to the model"),
        },
        AgentEvent::BackgroundTaskDone {
            task_id,
            command,
            exit_code,
        } => ProtocolEvent::Notice {
            session,
            kind: "background_task".into(),
            text: harness_agent::event::background_task_notice(*task_id, command, *exit_code),
        },
        AgentEvent::CheckpointSkipped { reason } => ProtocolEvent::Notice {
            session,
            kind: "checkpoint".into(),
            text: reason.clone(),
        },
        AgentEvent::MemoryNotice { text, .. } => ProtocolEvent::Notice {
            session,
            kind: "memory".into(),
            text: text.clone(),
        },
        AgentEvent::MemoriesUsed { revisions } => ProtocolEvent::MemoriesUsed {
            session,
            revisions: revisions.clone(),
        },
        AgentEvent::Compacted { detail, total } => ProtocolEvent::Compacted {
            session,
            detail: detail.clone(),
            total: *total,
        },
        AgentEvent::ApprovalPending { name, command } => ProtocolEvent::Approval {
            session,
            phase: harness_protocol::ApprovalPhase::Pending,
            name: name.clone(),
            command: command.clone(),
            decision: String::new(),
        },
        AgentEvent::ApprovalResolved {
            name,
            command,
            decision,
        } => ProtocolEvent::Approval {
            session,
            phase: harness_protocol::ApprovalPhase::Resolved,
            name: name.clone(),
            command: command.clone(),
            decision: decision.clone(),
        },
        AgentEvent::Retrying {
            attempt,
            max_attempts,
            delay_ms,
            error,
            switching_to,
            model,
            endpoint,
            status,
            detail,
        } => ProtocolEvent::Retry {
            session,
            attempt: *attempt,
            max_attempts: *max_attempts,
            delay_ms: *delay_ms,
            error: error.clone(),
            switching_to: switching_to.clone(),
            model: model.clone(),
            endpoint: endpoint.clone(),
            status: *status,
            detail: detail.clone(),
        },
        AgentEvent::Compression {
            mode,
            saved_tokens,
            total_saved_tokens,
            results_compressed,
        } => ProtocolEvent::Compression {
            session,
            mode: mode.clone(),
            saved_tokens: *saved_tokens,
            total_saved_tokens: *total_saved_tokens,
            results_compressed: *results_compressed,
        },
    })
}

/// One fleet lane event as its protocol shape. `None` for lane agent events
/// with no lane-activity slice (deltas, compaction notices, …).
pub fn fleet_event(session: &str, fleet: &str, event: &FleetEvent) -> Option<ProtocolEvent> {
    let session = session.to_string();
    let fleet = fleet.to_string();
    Some(match event {
        FleetEvent::TaskStarted { index, label, lane } => ProtocolEvent::FleetAgent {
            session,
            fleet,
            agent: *index,
            lane: lane.clone(),
            name: label.clone(),
            phase: harness_protocol::FleetAgentPhase::Started,
            tokens: 0,
            summary: String::new(),
        },
        FleetEvent::Agent { index, event } => {
            let (kind, text, tokens) = match event.as_ref() {
                AgentEvent::Token(t) => {
                    (harness_protocol::FleetActivityKind::Token, t.clone(), None)
                }
                AgentEvent::ToolStart { name, .. } => (
                    harness_protocol::FleetActivityKind::Tool,
                    name.clone(),
                    None,
                ),
                AgentEvent::Usage { tokens_used, .. } => (
                    harness_protocol::FleetActivityKind::Tokens,
                    String::new(),
                    Some(*tokens_used),
                ),
                // What made a lane look merely quiet before: it was refused
                // a command, nudged, compacted, or waiting out a retry.
                AgentEvent::ApprovalResolved {
                    command, decision, ..
                } if decision == "denied" => (
                    harness_protocol::FleetActivityKind::Note,
                    format!("could not run `{command}` (needs approval)"),
                    None,
                ),
                AgentEvent::Nudged { reason } => (
                    harness_protocol::FleetActivityKind::Note,
                    format!("nudged: {reason}"),
                    None,
                ),
                AgentEvent::Compacted { detail, .. } => (
                    harness_protocol::FleetActivityKind::Note,
                    format!("compacted: {detail}"),
                    None,
                ),
                AgentEvent::Retrying {
                    attempt,
                    max_attempts,
                    ..
                } => (
                    harness_protocol::FleetActivityKind::Note,
                    format!("retrying ({attempt}/{max_attempts})"),
                    None,
                ),
                _ => return None,
            };
            ProtocolEvent::FleetActivity {
                session,
                fleet,
                agent: *index,
                kind,
                text,
                tokens,
            }
        }
        FleetEvent::Budget { usage, limits } => ProtocolEvent::FleetBudget {
            session,
            fleet,
            tokens: usage.tokens,
            max_tokens: limits.max_tokens,
            requests: usage.requests,
            max_requests: limits.max_requests,
            spawns: usage.spawns,
            max_spawns: limits.max_spawns,
        },
        FleetEvent::TaskCompleted {
            index,
            label,
            lane,
            ok,
            stopped,
            tokens_used,
            summary,
        } => ProtocolEvent::FleetAgent {
            session,
            fleet,
            agent: *index,
            lane: lane.clone(),
            name: label.clone(),
            phase: if matches!(stopped, Some(harness_agent::fleet::LaneStop::Cancelled)) {
                harness_protocol::FleetAgentPhase::Cancelled
            } else if stopped.is_some() {
                harness_protocol::FleetAgentPhase::Partial
            } else if *ok {
                harness_protocol::FleetAgentPhase::Done
            } else {
                harness_protocol::FleetAgentPhase::Failed
            },
            tokens: *tokens_used,
            summary: summary.clone(),
        },
    })
}

/// A background task as its protocol shape.
pub fn task_summary(task: harness_tools::tasks::TaskSummary) -> harness_protocol::TaskSummary {
    harness_protocol::TaskSummary {
        id: task.id,
        command: task.command,
        running: task.running,
        exit_code: task.exit_code,
        killed: task.killed,
        elapsed_secs: task.elapsed_secs,
        last_line: task.last_line,
    }
}

/// A model-facing question as its protocol shape.
pub fn question(q: &harness_tools::Question) -> harness_protocol::Question {
    harness_protocol::Question {
        question: q.question.clone(),
        header: q.header.clone(),
        options: q
            .options
            .iter()
            .map(|c| harness_protocol::Choice {
                label: c.label.clone(),
                description: c.description.clone(),
            })
            .collect(),
        multi_select: q.multi_select,
    }
}

/// A client's answer as the tool-facing shape.
pub fn question_answer(a: harness_protocol::QuestionAnswer) -> harness_tools::QuestionAnswer {
    harness_tools::QuestionAnswer {
        header: a.header,
        question: a.question,
        selected: a.selected,
    }
}

/// A client's approval keyword as the gate's decision. Unknown keywords read
/// as a denial (with the client's message when present).
pub fn approval_decision(
    answer: harness_protocol::ApprovalAnswer,
) -> harness_permissions::ApprovalDecision {
    use harness_permissions::ApprovalDecision;
    match answer.decision.as_str() {
        "once" => ApprovalDecision::AllowOnce,
        "session" => ApprovalDecision::AllowSession,
        "project" => ApprovalDecision::AllowProject,
        "trash" => ApprovalDecision::MoveToTrash,
        "bypass" => ApprovalDecision::AllowAllBypass,
        _ => match answer.message {
            Some(msg) if !msg.trim().is_empty() => ApprovalDecision::DenyWithMessage(msg),
            _ => ApprovalDecision::Deny,
        },
    }
}

/// The gate's approval kind as its protocol shape.
pub fn approval_kind(kind: harness_permissions::ApprovalKind) -> harness_protocol::ApprovalKind {
    match kind {
        harness_permissions::ApprovalKind::Shell => harness_protocol::ApprovalKind::Shell,
        harness_permissions::ApprovalKind::FileEdit => harness_protocol::ApprovalKind::FileEdit,
        harness_permissions::ApprovalKind::TaskKill => harness_protocol::ApprovalKind::TaskKill,
        harness_permissions::ApprovalKind::McpTool => harness_protocol::ApprovalKind::McpTool,
    }
}

/// A dev server's lifecycle phase as its protocol shape.
pub fn preview_phase(phase: harness_preview::PreviewPhase) -> harness_protocol::PreviewPhase {
    match phase {
        harness_preview::PreviewPhase::Starting => harness_protocol::PreviewPhase::Starting,
        harness_preview::PreviewPhase::Ready => harness_protocol::PreviewPhase::Ready,
        harness_preview::PreviewPhase::Error => harness_protocol::PreviewPhase::Error,
        harness_preview::PreviewPhase::Stopped => harness_protocol::PreviewPhase::Stopped,
    }
}

/// A dev-server status snapshot as its protocol event.
pub fn preview_status(session: &str, status: &harness_preview::PreviewStatus) -> ProtocolEvent {
    ProtocolEvent::PreviewStatus {
        session: session.to_string(),
        phase: preview_phase(status.phase),
        name: status.name.clone(),
        command: status.command.clone(),
        url: status.url.clone(),
        port: status.port,
        message: status.message.clone(),
    }
}

/// A local model load phase as its protocol shape.
pub fn local_phase(phase: harness_local::LoadPhase) -> harness_protocol::LocalPhase {
    match phase {
        harness_local::LoadPhase::Starting => harness_protocol::LocalPhase::Starting,
        harness_local::LoadPhase::LoadingModel => harness_protocol::LocalPhase::Loading,
        harness_local::LoadPhase::Ready => harness_protocol::LocalPhase::Ready,
    }
}

/// A media library item as its wire shape.
pub fn media_item(item: harness_media::MediaItem) -> harness_protocol::MediaItem {
    harness_protocol::MediaItem {
        id: item.id,
        session: item.session,
        turn_seq: item.turn_seq,
        call_id: item.call_id,
        batch: item.batch,
        index: item.index,
        kind: item.kind.as_str().to_string(),
        model: item.model,
        prompt: item.prompt,
        params: item.params,
        refs: item.refs,
        path: item.path,
        poster: item.poster,
        bytes: item.bytes,
        width: item.width,
        height: item.height,
        duration_secs: item.duration_secs,
        cost_usd: item.cost_usd,
        status: item.status.as_str().to_string(),
        error: item.error,
        created_at: item.created_at,
        completed_at: item.completed_at,
        parent: item.parent,
        seed: item.seed,
        sources: item.sources.into_iter().map(media_source).collect(),
        agent_prompt: item.agent_prompt,
        provider: item.provider,
        progress: item.progress.map(|p| harness_protocol::MediaProgress {
            phase: p.phase,
            step: p.step,
            total: p.total,
            note: p.note,
        }),
    }
}

fn media_source(source: harness_media::MediaSource) -> harness_protocol::MediaSource {
    harness_protocol::MediaSource {
        path: source.path,
        origin: source.origin.as_str().to_string(),
        label: source.label,
        source: source.source,
        generation: source.generation,
        kind: source.kind,
        sha256: source.sha256,
    }
}

/// An upload-progress row as its wire shape.
pub fn media_upload(upload: harness_media::MediaUpload) -> harness_protocol::MediaUpload {
    harness_protocol::MediaUpload {
        id: upload.id,
        session: upload.session,
        label: upload.label,
        filename: upload.filename,
        kind: upload.kind,
        bytes_sent: upload.bytes_sent,
        bytes_total: upload.bytes_total,
        status: upload.status.as_str().to_string(),
        error: upload.error,
        started_at: upload.started_at,
    }
}

/// A catalog model as its picker summary.
pub fn media_model(model: &harness_media::MediaModel) -> harness_protocol::MediaModelSummary {
    harness_protocol::MediaModelSummary {
        id: model.id.clone(),
        display_name: model.display_name.clone(),
        kind: model.kind.as_str().to_string(),
        price: model.price_label(),
        developer: model.developer.clone(),
        summary: model.summary.clone().or_else(|| model.description.clone()),
        inputs: model.inputs.clone(),
    }
}

/// A destination namespace as its picker row.
pub fn media_namespace(ns: harness_media::HubNamespace) -> harness_protocol::MediaNamespace {
    harness_protocol::MediaNamespace {
        name: ns.name,
        kind: ns.kind.as_str().to_string(),
        role: ns.role,
        can_create: ns.can_create,
        repos: ns.repos,
    }
}
