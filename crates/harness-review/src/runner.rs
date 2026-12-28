//! The pipeline engine: walk the configured steps in order, threading each
//! step's reply into the next step's prompt. A single-agent step runs on one
//! fresh, isolated side agent; a fan-out step runs its agents as a parallel
//! [`harness_agent::fleet`], capped by `max_parallel`, and concatenates
//! their outputs (labeled, in agent order) as the step's reply.
//!
//! Isolation is the point. The verify step must judge the finders' candidates
//! from the *code*, not from the finders' reasoning — sharing a context would
//! anchor it. Every reviewer therefore runs on a detached side agent with the
//! same tools and an in-memory transcript that vanishes when the step ends.
//! In a chat with a combo the finders run on its review model and the
//! verifier on its verify model ([`ReviewModels`]); otherwise every step runs
//! on the configured `smol` role, falling back to the session model. Only the final
//! report survives, and the host injects it into the real session (via
//! [`Agent::inject_exchange`]) so a follow-up "fix 1 and 3" has the findings in
//! context.

use std::path::{Path, PathBuf};

use harness_agent::fleet::{self, FleetEvent, SubagentTask};
use harness_agent::{Agent, AgentError, AgentEvent, StageModel};
use tokio_util::sync::CancellationToken;

use crate::config::{ReviewConfig, ReviewStep, StepAgent};
use crate::findings::ReviewReport;
use crate::target::{resolve_target, ReviewInput, ReviewTarget};
use crate::ReviewError;

/// Progress surfaced to a host (CLI/UI) as a review runs.
#[derive(Debug, Clone)]
pub enum ReviewEvent {
    /// The pipeline began: what it reviews and the step names, in order.
    Started { target: String, steps: Vec<String> },
    /// A step began (index is 0-based; total is the step count). `agents` is
    /// the lane labels, in order — more than one means the step fans out.
    /// `seat` is the combo stage and model running it, when a combo is.
    StepStarted {
        index: usize,
        total: usize,
        name: String,
        agents: Vec<String>,
        seat: Option<StageModel>,
    },
    /// A streaming/tool event from a single-agent step's reviewer.
    Agent(AgentEvent),
    /// A lane event from a fan-out step, carried verbatim from the fleet. Hosts
    /// route it straight through their existing fleet-lane rendering (the
    /// lanes ARE a fleet), so the two surfaces can't drift; the `index` inside
    /// is the lane number.
    Fleet(FleetEvent),
    /// A step finished.
    StepCompleted { index: usize, name: String },
    /// The pipeline finished; the report is also returned from `run`.
    /// `tokens_used` is the estimated total across every reviewer agent.
    Completed {
        findings: usize,
        parsed: bool,
        tokens_used: usize,
    },
}

/// The models a combo puts on a review: one to find problems, one to check
/// that each finding is real.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewModels {
    pub review: StageModel,
    pub verify: StageModel,
}

impl ReviewModels {
    /// The stage that runs `step`.
    pub fn for_step(&self, step: &ReviewStep) -> &StageModel {
        if step.verifies() {
            &self.verify
        } else {
            &self.review
        }
    }
}

/// Drives a [`ReviewConfig`] against a workspace.
pub struct ReviewRunner {
    config: ReviewConfig,
    target: ReviewTarget,
    workspace_root: PathBuf,
    cancel: CancellationToken,
    models: Option<ReviewModels>,
}

impl ReviewRunner {
    pub fn new(config: ReviewConfig, target: ReviewTarget, workspace_root: &Path) -> Self {
        Self {
            config,
            target,
            workspace_root: workspace_root.to_path_buf(),
            cancel: CancellationToken::new(),
            models: None,
        }
    }

    /// Run the steps on a combo's review and verify models instead of the
    /// `smol` role.
    pub fn with_models(mut self, models: ReviewModels) -> Self {
        self.models = Some(models);
        self
    }

    /// A fresh, isolated reviewer for `step`.
    fn reviewer(&self, agent: &Agent, step: &ReviewStep) -> Result<Agent, AgentError> {
        match &self.models {
            Some(models) => agent.side_agent_for(models.for_step(step)),
            None => agent.side_agent(),
        }
    }

    /// Install a stop signal: cancelling it ends the in-flight step's stream
    /// and the pipeline returns [`ReviewError::Cancelled`] instead of a report.
    pub fn with_cancel(mut self, cancel: CancellationToken) -> Self {
        self.cancel = cancel;
        self
    }

    /// Run every step in order and parse the last step's reply as the report.
    ///
    /// Takes the session agent only to spawn detached side agents from it —
    /// the session's transcript is never touched here.
    pub async fn run<F>(&self, agent: &Agent, mut on_event: F) -> Result<ReviewReport, ReviewError>
    where
        F: FnMut(&ReviewEvent),
    {
        let input = resolve_target(&self.workspace_root, self.target.clone())?;
        // A review is a root turn's worth of delegated work: its reviewers
        // spend from the tree wallet, which only a root turn resets. Without
        // this, reviews run outside a turn would drain it review by review.
        if let Some(tree) = &agent.config().tree {
            tree.reset();
        }
        let steps = self.config.resolved_steps();
        on_event(&ReviewEvent::Started {
            target: input.target.label(),
            steps: steps.iter().map(|s| s.name.clone()).collect(),
        });

        let mut previous = String::new();
        let mut tokens_used = 0usize;
        for (index, step) in steps.iter().enumerate() {
            let agents = step.resolved_agents();
            on_event(&ReviewEvent::StepStarted {
                index,
                total: steps.len(),
                name: step.name.clone(),
                agents: agents.iter().map(|a| a.name.clone()).collect(),
                seat: self.models.as_ref().map(|m| m.for_step(step).clone()),
            });

            let (text, step_tokens) = if agents.len() == 1 {
                self.run_single(
                    agent,
                    step,
                    &agents[0].prompt,
                    &input,
                    &previous,
                    index,
                    |e| on_event(e),
                )
                .await?
            } else {
                self.run_fan_out(agent, step, &agents, &input, &previous, index, |e| {
                    on_event(e)
                })
                .await?
            };
            previous = text;
            tokens_used += step_tokens;

            // A cancel means the user stopped the review — but only abandon it
            // if there is more work to run: a cancel that lands during (or in
            // the race just after) the *final* step must not throw away a
            // report that is already in `previous`. So bail only when steps
            // remain; otherwise fall through and parse what we have. The spend
            // so far is real — carry it out so hosts can report it.
            let more_steps = index + 1 < steps.len();
            if self.cancel.is_cancelled() && more_steps {
                return Err(ReviewError::Cancelled { tokens_used });
            }
            on_event(&ReviewEvent::StepCompleted {
                index,
                name: step.name.clone(),
            });
        }

        let report = ReviewReport::parse(&previous);
        on_event(&ReviewEvent::Completed {
            findings: report.findings.len(),
            parsed: report.parsed,
            tokens_used,
        });
        Ok(report)
    }

    /// One reviewer on one side agent, streaming its events unwrapped.
    /// Returns the reply and the reviewer's token cost.
    #[allow(clippy::too_many_arguments)]
    async fn run_single<F>(
        &self,
        agent: &Agent,
        step: &ReviewStep,
        template: &str,
        input: &ReviewInput,
        previous: &str,
        step_index: usize,
        mut on_event: F,
    ) -> Result<(String, usize), ReviewError>
    where
        F: FnMut(&ReviewEvent),
    {
        let prompt = render_prompt(
            template,
            input,
            previous,
            self.config.max_findings,
            step_index,
        );
        let mut side = self.reviewer(agent, step)?;
        side.set_cancel_token(self.cancel.clone());
        let text = side
            .run_turn(prompt, |e| on_event(&ReviewEvent::Agent(e.clone())))
            .await?;
        Ok((text, side.tokens_used()))
    }

    /// A fan-out step: every reviewer as a parallel fleet task, outputs
    /// concatenated under `###` headings in agent order. One lane failing is
    /// reported inline (the verifier reads what survived); every lane failing
    /// fails the step with the first error. Returns the combined reply and the
    /// lanes' summed token cost.
    #[allow(clippy::too_many_arguments)]
    async fn run_fan_out<F>(
        &self,
        agent: &Agent,
        step: &ReviewStep,
        agents: &[StepAgent],
        input: &ReviewInput,
        previous: &str,
        step_index: usize,
        mut on_event: F,
    ) -> Result<(String, usize), ReviewError>
    where
        F: FnMut(&ReviewEvent),
    {
        let tasks: Vec<SubagentTask> = agents
            .iter()
            .map(|a| {
                SubagentTask::new(
                    a.name.clone(),
                    render_prompt(
                        &a.prompt,
                        input,
                        previous,
                        self.config.max_findings,
                        step_index,
                    ),
                )
            })
            .collect();

        let outcomes = fleet::run_fleet(
            |_, _| self.reviewer(agent, step),
            tasks,
            fleet::FleetLimits::with_concurrency(self.config.max_parallel),
            self.cancel.clone(),
            // A fan-out step's lanes are a fleet; forward each event verbatim so
            // hosts render it through their existing fleet-lane path.
            |event| on_event(&ReviewEvent::Fleet(event.clone())),
        )
        .await?;

        let tokens: usize = outcomes.iter().map(|o| o.tokens_used).sum();
        // Every lane *erroring* fails the step: nothing survived, so surface
        // the first error rather than feeding the next step an all-failure
        // report. Lanes that were merely stopped (a cancel, a clock) still
        // carry their partial replies, and the pipeline's own cancel check
        // decides what happens to those.
        if outcomes.iter().all(|o| o.result.is_err()) {
            let first = outcomes.into_iter().find_map(|o| o.result.err()).ok_or(
                ReviewError::EmptyFleet {
                    step: step_index + 1,
                },
            )?;
            return Err(first.into());
        }

        Ok((fleet::combine_outcomes(&outcomes, "reviewer"), tokens))
    }
}

/// Fill a step template's placeholders in a single pass over the template, so
/// placeholder-looking text *inside* substituted content is never re-expanded
/// — a diff that itself contains `{{previous}}` (reviewing this crate's own
/// prompts, or any mustache-templated codebase) stays literal — and the
/// up-to-60k diff is copied exactly once per prompt. Unknown placeholders pass
/// through untouched (a typo shows up in the prompt rather than silently
/// vanishing).
fn render_prompt(
    template: &str,
    input: &ReviewInput,
    previous: &str,
    max_findings: usize,
    step_index: usize,
) -> String {
    let previous = if step_index == 0 && previous.is_empty() {
        "(this is the first step — there is no previous output)"
    } else {
        previous
    };
    let max_findings = max_findings.to_string();
    let values: [(&str, &str); 4] = [
        ("{{target}}", &input.description),
        ("{{diff}}", &input.diff),
        ("{{previous}}", previous),
        ("{{max_findings}}", &max_findings),
    ];

    let mut out = String::with_capacity(template.len() + input.diff.len() + previous.len());
    let mut rest = template;
    loop {
        // The earliest placeholder in what remains of the *template* — never
        // in already-substituted output.
        let next = values
            .iter()
            .filter_map(|(key, value)| rest.find(key).map(|at| (at, *key, *value)))
            .min_by_key(|(at, _, _)| *at);
        match next {
            Some((at, key, value)) => {
                out.push_str(&rest[..at]);
                out.push_str(value);
                rest = &rest[at + key.len()..];
            }
            None => {
                out.push_str(rest);
                return out;
            }
        }
    }
}

/// How the user half of a review's exchange opens (see [`session_exchange`]).
const REVIEW_REQUEST: &str = "Run a code review of the ";

/// Whether a stored user message is the one a finished review put in the
/// transcript, rather than something the user typed.
pub fn is_review_request(text: &str) -> bool {
    text.starts_with(REVIEW_REQUEST)
}

/// The synthetic exchange a host injects into the real session after a review,
/// so follow-up turns ("fix 1 and 3") have the findings in context.
pub fn session_exchange(target: &ReviewTarget, report: &ReviewReport) -> (String, String) {
    let user = format!("{REVIEW_REQUEST}{} in this workspace.", target.label());
    let mut assistant = report.to_markdown();
    if !report.findings.is_empty() {
        assistant.push_str(
            "\n\nTell me which findings to fix (e.g. \"fix 1 and 3\") and I'll apply them.",
        );
    }
    (user, assistant)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::findings::Finding;

    fn input() -> ReviewInput {
        ReviewInput {
            target: ReviewTarget::Uncommitted,
            description: "uncommitted changes".into(),
            diff: "+ let x = 1;".into(),
        }
    }

    #[test]
    fn placeholders_fill_and_first_step_gets_a_previous_note() {
        let out = render_prompt(
            "T:{{target}} D:{{diff}} P:{{previous}} N:{{max_findings}}",
            &input(),
            "",
            7,
            0,
        );
        assert_eq!(
            out,
            "T:uncommitted changes D:+ let x = 1; P:(this is the first step — there is no previous output) N:7"
        );

        let later = render_prompt("P:{{previous}}", &input(), "candidates…", 7, 1);
        assert_eq!(later, "P:candidates…");
    }

    #[test]
    fn placeholders_inside_substituted_content_stay_literal() {
        // A diff that itself contains placeholder syntax (reviewing this
        // crate's own prompts, or any mustache-templated repo) must not be
        // re-expanded by later substitutions.
        let tricky = ReviewInput {
            target: ReviewTarget::Uncommitted,
            description: "uncommitted changes".into(),
            diff: "+ keep {{previous}} and {{max_findings}} literal".into(),
        };
        let out = render_prompt("D:{{diff}} P:{{previous}}", &tricky, "CANDIDATES", 7, 1);
        assert_eq!(
            out,
            "D:+ keep {{previous}} and {{max_findings}} literal P:CANDIDATES"
        );
    }

    #[test]
    fn unknown_placeholders_pass_through() {
        let out = render_prompt("{{tarjet}}", &input(), "", 5, 0);
        assert_eq!(out, "{{tarjet}}");
    }

    #[test]
    fn session_exchange_carries_findings_and_a_fix_hint() {
        let report = ReviewReport {
            findings: vec![Finding {
                title: "Fix the pager".into(),
                file: "src/pager.rs".into(),
                line: Some(42),
                ..Default::default()
            }],
            parsed: true,
            ..Default::default()
        };
        let (user, assistant) = session_exchange(&ReviewTarget::BaseBranch("main".into()), &report);
        assert!(user.contains("changes against `main`"));
        assert!(assistant.contains("src/pager.rs:42"));
        assert!(assistant.contains("fix 1 and 3"));

        // A clean review doesn't ask the user to fix anything.
        let (_, clean) = session_exchange(&ReviewTarget::Uncommitted, &ReviewReport::parse("{}"));
        assert!(!clean.contains("fix 1 and 3"));
    }
}
