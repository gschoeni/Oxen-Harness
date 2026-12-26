//! Lineups: named sets of stage models.
//!
//! One model doing everything is the expensive default. A lineup says which
//! model plans, which implements, which reviews, which checks the review's
//! findings and which fixes them, so the costly model is paid only where its
//! judgement matters. A chat picks a lineup where it would pick a model.
//!
//! Lineups live in `~/.oxen-harness/lineups.json` and, for ones a repository
//! wants to share, in `<project>/.oxen-harness/lineups.json`. A name defined
//! in both resolves to the project's.
//!
//! This module owns the file format, the merge, and the rule for which model
//! a stage runs on. It knows nothing about clients or agents: hosts ask it
//! for a [`Seat`] and do the swap themselves.

use std::path::{Path, PathBuf};

use harness_config::{paths, read_versioned, write_versioned};
use serde::{Deserialize, Serialize};

use crate::RuntimeError;

/// Schema version for `lineups.json`.
pub const SCHEMA_VERSION: u32 = 1;

/// Where a repository keeps the lineups it shares.
pub const PROJECT_LINEUPS_FILE: &str = ".oxen-harness/lineups.json";

/// A stage of work the harness knows how to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Read-only research that ends in a plan the user approves.
    Plan,
    /// Ordinary turns: writing the code.
    Implement,
    /// Finding problems in a diff, in a fresh context.
    Review,
    /// Checking that each finding is real, in a fresh context.
    Verify,
    /// The turn that fixes the findings the user chose.
    Fix,
}

impl Stage {
    /// Every stage, in the order work moves through them.
    pub const ALL: [Stage; 5] = [
        Stage::Plan,
        Stage::Implement,
        Stage::Review,
        Stage::Verify,
        Stage::Fix,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Stage::Plan => "plan",
            Stage::Implement => "implement",
            Stage::Review => "review",
            Stage::Verify => "verify",
            Stage::Fix => "fix",
        }
    }

    pub fn parse(name: &str) -> Option<Stage> {
        let name = name.trim();
        Stage::ALL
            .into_iter()
            .find(|s| s.name().eq_ignore_ascii_case(name))
    }

    /// One line on what the stage's model does, for pickers and editors.
    pub fn blurb(self) -> &'static str {
        match self {
            Stage::Plan => "researches and writes the plan you approve",
            Stage::Implement => "writes the code",
            Stage::Review => "looks for problems in the diff",
            Stage::Verify => "checks each finding is real",
            Stage::Fix => "fixes the findings you choose",
        }
    }

    /// The stage whose seat this one takes when it names no model of its
    /// own. `Implement` has no parent: it falls back to the chat's model.
    pub fn inherits(self) -> Option<Stage> {
        match self {
            Stage::Implement => None,
            Stage::Plan | Stage::Review | Stage::Fix => Some(Stage::Implement),
            Stage::Verify => Some(Stage::Review),
        }
    }
}

/// One stage of a lineup, as written in the file. Every field but `stage`
/// is optional: an entry that names no model inherits one (see
/// [`Stage::inherits`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StageSpec {
    /// The stage's name. The built-in ones are [`Stage`]'s; any other name
    /// is kept on disk untouched so a hand-edited lineup can carry stages a
    /// later release learns to run.
    pub stage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Reasoning effort for the stage's calls (`low`, `medium`, `high`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Service tier for the stage's calls (e.g. `ultrafast`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    /// Extra instructions for the stage. Reserved for custom stages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

/// Models for work that isn't a stage: the same roles `limits.json` routes
/// for single-model chats. Unset roles keep the `limits.json` choice.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Utility {
    /// Bulk mechanical work: subagent lanes, the plan check, side tasks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smol: Option<String>,
    /// Compaction summaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

impl Utility {
    fn is_empty(&self) -> bool {
        self.smol.is_none() && self.summary.is_none()
    }
}

/// A named set of stage models.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Lineup {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Run every stage without stopping for approval: the plan is accepted
    /// as written, and review, verify and fix follow the implementation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
    /// Stop an auto run once the chat has spent this many dollars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_usd: Option<f64>,
    /// The stages, in running order.
    #[serde(default)]
    pub stages: Vec<StageSpec>,
    #[serde(default, skip_serializing_if = "Utility::is_empty")]
    pub utility: Utility,
}

/// What a stage runs on once inheritance is settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seat {
    pub model: String,
    pub effort: Option<String>,
    pub tier: Option<String>,
}

impl Lineup {
    /// A lineup with every built-in stage listed and nothing chosen yet, so
    /// each stage starts out on the chat's model.
    pub fn blank(name: impl Into<String>) -> Self {
        Lineup {
            name: name.into(),
            stages: Stage::ALL
                .into_iter()
                .map(|stage| StageSpec {
                    stage: stage.name().to_string(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    /// The file's entry for `stage`, if it has one.
    pub fn spec(&self, stage: Stage) -> Option<&StageSpec> {
        self.stages
            .iter()
            .find(|spec| Stage::parse(&spec.stage) == Some(stage))
    }

    /// What `stage` runs on. A stage that names no model takes its parent's
    /// whole seat (see [`Stage::inherits`]), then applies any effort or tier
    /// of its own; `Implement` with no model runs on `chat_model`.
    pub fn seat(&self, stage: Stage, chat_model: &str) -> Seat {
        let spec = self.spec(stage);
        let model = spec
            .and_then(|s| s.model.as_deref())
            .filter(|m| !m.trim().is_empty());
        let mut seat = match (model, stage.inherits()) {
            (Some(model), _) => Seat {
                model: model.trim().to_string(),
                effort: None,
                tier: None,
            },
            (None, Some(parent)) => self.seat(parent, chat_model),
            (None, None) => Seat {
                model: chat_model.to_string(),
                effort: None,
                tier: None,
            },
        };
        if let Some(spec) = spec {
            if spec.effort.is_some() {
                seat.effort = spec.effort.clone();
            }
            if spec.tier.is_some() {
                seat.tier = spec.tier.clone();
            }
        }
        seat
    }

    /// Put `stage` on `model`, or back to inheriting with `None`. Changing
    /// the model drops the stage's tier: tiers are offered per model.
    pub fn set_model(&mut self, stage: Stage, model: Option<String>) {
        let model = model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        match self
            .stages
            .iter_mut()
            .find(|spec| Stage::parse(&spec.stage) == Some(stage))
        {
            Some(spec) => {
                if spec.model != model {
                    spec.tier = None;
                }
                spec.model = model;
            }
            None => {
                let at = self
                    .stages
                    .iter()
                    .position(|spec| {
                        Stage::parse(&spec.stage).is_some_and(|other| {
                            Stage::ALL.iter().position(|s| *s == other)
                                > Stage::ALL.iter().position(|s| *s == stage)
                        })
                    })
                    .unwrap_or(self.stages.len());
                self.stages.insert(
                    at,
                    StageSpec {
                        stage: stage.name().to_string(),
                        model,
                        ..Default::default()
                    },
                );
            }
        }
    }

    /// Every distinct model the lineup names, in stage order then utility.
    pub fn models(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        let named = self
            .stages
            .iter()
            .filter_map(|s| s.model.as_deref())
            .chain(self.utility.smol.as_deref())
            .chain(self.utility.summary.as_deref());
        for model in named {
            if !model.trim().is_empty() && !out.contains(&model) {
                out.push(model);
            }
        }
        out
    }

    /// The lineup in one line, for a picker row: each stage with a model of
    /// its own (`plan fable · implement flash · review astra`). Stages that
    /// inherit are left out, since the line would repeat a model.
    pub fn summary(&self) -> String {
        let parts: Vec<String> = Stage::ALL
            .into_iter()
            .filter_map(|stage| {
                let model = self.spec(stage)?.model.as_deref()?.trim();
                (!model.is_empty()).then(|| format!("{} {model}", stage.name()))
            })
            .collect();
        if parts.is_empty() {
            "every stage on the chat's model".to_string()
        } else {
            parts.join(" · ")
        }
    }

    /// What is wrong with this lineup, in words a person can act on. Empty
    /// when it is fine to save.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        let name = self.name.trim();
        if name.is_empty() {
            out.push("a lineup needs a name".to_string());
        } else if name.chars().count() > 40 {
            out.push("a lineup's name can be at most 40 characters".to_string());
        } else if name.contains(['=', ',']) || name.chars().any(char::is_control) {
            out.push("a lineup's name can't contain `=`, `,` or control characters".to_string());
        }
        let mut seen: Vec<&str> = Vec::new();
        for spec in &self.stages {
            let stage = spec.stage.trim();
            if stage.is_empty() {
                out.push("a stage needs a name".to_string());
            } else if seen.iter().any(|s| s.eq_ignore_ascii_case(stage)) {
                out.push(format!("the `{stage}` stage is listed twice"));
            } else {
                seen.push(stage);
            }
        }
        if self
            .max_usd
            .is_some_and(|cap| !cap.is_finite() || cap <= 0.0)
        {
            out.push("max_usd must be more than zero".to_string());
        }
        out
    }

    /// Fail with every problem in one message, or pass.
    pub fn check(&self) -> Result<(), RuntimeError> {
        let problems = self.problems();
        if problems.is_empty() {
            Ok(())
        } else {
            Err(RuntimeError::Invalid(problems.join("; ")))
        }
    }
}

/// Parse a lineup written on one line: `plan=a,implement=b,review=c`, with
/// the optional words `auto` and `max=5`, and `smol=`/`summary=` for the
/// utility roles. What `--lineup` takes when no saved lineup has that name,
/// and what `/lineup new NAME …` takes.
pub fn parse_inline(name: &str, spec: &str) -> Result<Lineup, RuntimeError> {
    let mut lineup = Lineup {
        name: name.trim().to_string(),
        ..Default::default()
    };
    let invalid = |msg: String| RuntimeError::Invalid(msg);
    for part in spec
        .split([',', ' '])
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        if part.eq_ignore_ascii_case("auto") {
            lineup.auto = true;
            continue;
        }
        let Some((key, value)) = part.split_once('=') else {
            return Err(invalid(format!(
                "`{part}` isn't `stage=model`; stages are plan, implement, review, verify, fix"
            )));
        };
        let (key, value) = (key.trim(), value.trim());
        if value.is_empty() {
            return Err(invalid(format!("`{key}=` names no model")));
        }
        match key.to_ascii_lowercase().as_str() {
            "max" | "max_usd" => {
                let cap: f64 = value
                    .trim_start_matches('$')
                    .parse()
                    .map_err(|_| invalid(format!("`{value}` isn't a dollar amount")))?;
                lineup.max_usd = Some(cap);
            }
            "smol" => lineup.utility.smol = Some(value.to_string()),
            "summary" => lineup.utility.summary = Some(value.to_string()),
            other => match Stage::parse(other) {
                Some(stage) => lineup.set_model(stage, Some(value.to_string())),
                None => {
                    return Err(invalid(format!(
                        "`{key}` isn't a stage; stages are plan, implement, review, verify, fix"
                    )))
                }
            },
        }
    }
    if lineup.stages.is_empty() {
        return Err(invalid(
            "a lineup needs at least one `stage=model`, e.g. plan=MODEL,implement=MODEL".into(),
        ));
    }
    lineup.check()?;
    Ok(lineup)
}

/// Where a lineup is saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// `~/.oxen-harness/lineups.json`: follows the user between projects.
    User,
    /// `<project>/.oxen-harness/lineups.json`: travels with the repository.
    Project,
}

/// A lineup and where it came from.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    #[serde(flatten)]
    pub lineup: Lineup,
    pub scope: Scope,
}

/// The file's shape.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct LineupsFile {
    #[serde(default)]
    lineups: Vec<Lineup>,
}

/// The two files a workspace's lineups come from. Explicit, so the merge is
/// testable without pointing the process at a temp home.
#[derive(Debug, Clone)]
pub struct Files {
    pub user: Option<PathBuf>,
    pub project: Option<PathBuf>,
    /// Whether a save to the user's file is committed to the versioned
    /// config repo. Only true for the real `~/.oxen-harness`.
    pub snapshot: bool,
}

impl Files {
    /// The user's file and, when a workspace is open, the project's.
    pub fn for_workspace(workspace: Option<&Path>) -> Self {
        Files {
            user: paths::base_dir().ok().map(|dir| dir.join("lineups.json")),
            project: workspace.map(|root| root.join(PROJECT_LINEUPS_FILE)),
            snapshot: true,
        }
    }

    fn path(&self, scope: Scope) -> Result<&Path, RuntimeError> {
        match scope {
            Scope::User => self.user.as_deref().ok_or_else(|| {
                RuntimeError::Invalid("no home directory to save a lineup in".into())
            }),
            Scope::Project => self.project.as_deref().ok_or_else(|| {
                RuntimeError::Invalid("no project is open to save a lineup in".into())
            }),
        }
    }

    fn read(&self, scope: Scope) -> Vec<Lineup> {
        self.path(scope)
            .map(|path| read_versioned::<LineupsFile>(path).1.lineups)
            .unwrap_or_default()
    }

    /// Every lineup for this workspace, the user's first then the project's.
    /// A name in both resolves to the project's entry, in the user's slot.
    pub fn list(&self) -> Vec<Entry> {
        let mut out: Vec<Entry> = Vec::new();
        for scope in [Scope::User, Scope::Project] {
            for lineup in self.read(scope) {
                if lineup.name.trim().is_empty() {
                    continue;
                }
                let entry = Entry { lineup, scope };
                match out
                    .iter_mut()
                    .find(|e| same_name(&e.lineup.name, &entry.lineup.name))
                {
                    Some(existing) => *existing = entry,
                    None => out.push(entry),
                }
            }
        }
        out
    }

    /// The lineup called `name` (case ignored), if one is saved.
    pub fn find(&self, name: &str) -> Option<Lineup> {
        self.list()
            .into_iter()
            .find(|e| same_name(&e.lineup.name, name))
            .map(|e| e.lineup)
    }

    /// Save `lineup` in `scope`, replacing one of the same name there.
    pub fn save(&self, scope: Scope, lineup: &Lineup) -> Result<(), RuntimeError> {
        lineup.check()?;
        let path = self.path(scope)?;
        let mut lineups = self.read(scope);
        match lineups
            .iter_mut()
            .find(|l| same_name(&l.name, &lineup.name))
        {
            Some(existing) => *existing = lineup.clone(),
            None => lineups.push(lineup.clone()),
        }
        self.write(
            scope,
            path,
            lineups,
            &format!("lineup: save {}", lineup.name.trim()),
        )
    }

    /// Delete the lineup called `name` from `scope`. `false` when that scope
    /// has no such lineup.
    pub fn remove(&self, scope: Scope, name: &str) -> Result<bool, RuntimeError> {
        let path = self.path(scope)?;
        let mut lineups = self.read(scope);
        let before = lineups.len();
        lineups.retain(|l| !same_name(&l.name, name));
        if lineups.len() == before {
            return Ok(false);
        }
        self.write(
            scope,
            path,
            lineups,
            &format!("lineup: remove {}", name.trim()),
        )?;
        Ok(true)
    }

    fn write(
        &self,
        scope: Scope,
        path: &Path,
        lineups: Vec<Lineup>,
        message: &str,
    ) -> Result<(), RuntimeError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        write_versioned(path, SCHEMA_VERSION, &LineupsFile { lineups })?;
        // Only the user's file lives in the versioned config repo; a
        // project's file is versioned by the project.
        if scope == Scope::User && self.snapshot {
            crate::config_repo::snapshot(message);
        }
        Ok(())
    }
}

fn same_name(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// A chat's lineup, kept in its `session_state` so a resumed chat picks up
/// at the stage it left.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatLineup {
    /// The lineup as it was when chosen. A saved lineup of the same name
    /// replaces it at each stage change, so edits reach a running chat; an
    /// unsaved one (`--lineup plan=…`) runs from this copy.
    pub lineup: Lineup,
    /// The stage the chat is in.
    pub stage: Stage,
    /// The model the chat was on when the lineup was chosen: what
    /// `Implement` runs on when the lineup names no model for it, and what
    /// the chat returns to when the lineup is turned off.
    pub base_model: String,
    /// The next turn fixes review findings, then the chat returns to
    /// `Implement`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fix_next: bool,
    /// The next turn runs an approved plan: it must not be sent back through
    /// the plan check.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plan_approved: bool,
}

/// What a chat's lineup decides for one turn (see [`ChatLineup::next_turn`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnPlan {
    pub stage: Stage,
    /// Ask the utility model whether this prompt should be planned first.
    pub check_for_plan: bool,
}

impl ChatLineup {
    pub fn new(lineup: Lineup, base_model: impl Into<String>) -> Self {
        ChatLineup {
            lineup,
            stage: Stage::Implement,
            base_model: base_model.into(),
            fix_next: false,
            plan_approved: false,
        }
    }

    /// What `stage` runs on in this chat.
    pub fn seat(&self, stage: Stage) -> Seat {
        self.lineup.seat(stage, &self.base_model)
    }

    /// What the chat's current stage runs on.
    pub fn current_seat(&self) -> Seat {
        self.seat(self.stage)
    }

    /// The stage the next turn runs in, and whether the plan check should
    /// read its prompt first. Consumes the one-turn flags, so call it once
    /// per turn.
    ///
    /// - Plan mode on: the plan stage, whatever came before.
    /// - Right after a review: one turn on the fix stage.
    /// - Otherwise: implement. The plan check may still send the prompt to
    ///   the plan stage, unless this turn runs a plan that was just
    ///   approved or planning would use the same model anyway.
    pub fn next_turn(&mut self, plan_mode: bool) -> TurnPlan {
        let fix = std::mem::take(&mut self.fix_next);
        let approved = std::mem::take(&mut self.plan_approved);
        let stage = if plan_mode {
            Stage::Plan
        } else if fix && self.stage == Stage::Fix {
            Stage::Fix
        } else {
            Stage::Implement
        };
        TurnPlan {
            stage,
            check_for_plan: stage == Stage::Implement
                && !approved
                && self.seat(Stage::Plan).model != self.seat(Stage::Implement).model,
        }
    }

    /// A review just produced findings: the chat moves to the fix stage for
    /// its next turn.
    pub fn review_found_problems(&mut self) {
        self.stage = Stage::Fix;
        self.fix_next = true;
    }

    /// Take the saved lineup of the same name, if there still is one.
    pub fn refresh(&mut self, files: &Files) {
        if let Some(saved) = files.find(&self.lineup.name) {
            self.lineup = saved;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(dir: &Path) -> Files {
        Files {
            user: Some(dir.join("home/lineups.json")),
            project: Some(dir.join("repo").join(PROJECT_LINEUPS_FILE)),
            snapshot: false,
        }
    }

    fn frugal() -> Lineup {
        parse_inline("frugal", "plan=fable,implement=flash,review=astra").unwrap()
    }

    #[test]
    fn a_stage_with_no_model_takes_its_parents_seat() {
        let lineup = frugal();
        let seat = |stage| lineup.seat(stage, "chat-model").model;
        assert_eq!(seat(Stage::Plan), "fable");
        assert_eq!(seat(Stage::Implement), "flash");
        assert_eq!(seat(Stage::Review), "astra");
        // Verify follows review: an independent checker by default.
        assert_eq!(seat(Stage::Verify), "astra");
        // Fix follows implement: the model that wrote the code repairs it.
        assert_eq!(seat(Stage::Fix), "flash");
    }

    #[test]
    fn implement_with_no_model_runs_on_the_chats_model() {
        let lineup = parse_inline("planner", "plan=fable").unwrap();
        assert_eq!(
            lineup.seat(Stage::Implement, "chat-model").model,
            "chat-model"
        );
        assert_eq!(lineup.seat(Stage::Fix, "chat-model").model, "chat-model");
        assert_eq!(lineup.seat(Stage::Verify, "chat-model").model, "chat-model");
        assert_eq!(lineup.seat(Stage::Plan, "chat-model").model, "fable");
    }

    #[test]
    fn effort_and_tier_follow_the_model_unless_the_stage_sets_its_own() {
        let mut lineup = frugal();
        let review = lineup
            .stages
            .iter_mut()
            .find(|s| s.stage == "review")
            .unwrap();
        review.effort = Some("high".into());
        review.tier = Some("ultrafast".into());
        // Verify inherits the review seat whole…
        let verify = lineup.seat(Stage::Verify, "c");
        assert_eq!(
            (verify.effort.as_deref(), verify.tier.as_deref()),
            (Some("high"), Some("ultrafast"))
        );
        // …until it says otherwise, and an effort alone keeps the model.
        lineup.stages.push(StageSpec {
            stage: "verify".into(),
            effort: Some("low".into()),
            ..Default::default()
        });
        let verify = lineup.seat(Stage::Verify, "c");
        assert_eq!(verify.model, "astra");
        assert_eq!(verify.effort.as_deref(), Some("low"));
        // A stage with its own model starts clean: no borrowed effort.
        lineup.set_model(Stage::Verify, Some("flash".into()));
        let verify = lineup.seat(Stage::Verify, "c");
        assert_eq!((verify.model.as_str(), verify.tier), ("flash", None));
        assert_eq!(verify.effort.as_deref(), Some("low"));
    }

    #[test]
    fn setting_a_model_keeps_stages_in_running_order_and_drops_a_stale_tier() {
        let mut lineup = Lineup {
            name: "x".into(),
            ..Default::default()
        };
        lineup.set_model(Stage::Fix, Some("flash".into()));
        lineup.set_model(Stage::Plan, Some("fable".into()));
        lineup.set_model(Stage::Review, Some("astra".into()));
        let order: Vec<&str> = lineup.stages.iter().map(|s| s.stage.as_str()).collect();
        assert_eq!(order, ["plan", "review", "fix"]);

        lineup.stages[0].tier = Some("ultrafast".into());
        lineup.set_model(Stage::Plan, Some("fable".into()));
        assert_eq!(lineup.stages[0].tier.as_deref(), Some("ultrafast"));
        lineup.set_model(Stage::Plan, Some("other".into()));
        assert_eq!(lineup.stages[0].tier, None);
        lineup.set_model(Stage::Plan, None);
        assert_eq!(lineup.seat(Stage::Plan, "chat").model, "chat");
    }

    #[test]
    fn the_one_line_form_reads_stages_roles_and_run_options() {
        let lineup = parse_inline(
            "night",
            "plan=fable, implement=flash review=astra smol=flash auto max=$7.50",
        )
        .unwrap();
        assert!(lineup.auto);
        assert_eq!(lineup.max_usd, Some(7.5));
        assert_eq!(lineup.utility.smol.as_deref(), Some("flash"));
        assert_eq!(lineup.models(), ["fable", "flash", "astra"]);
        assert_eq!(
            lineup.summary(),
            "plan fable · implement flash · review astra"
        );

        let error = |spec| parse_inline("x", spec).unwrap_err().to_string();
        assert!(error("plan").contains("stage=model"), "{}", error("plan"));
        assert!(error("deploy=m").contains("isn't a stage"));
        assert!(error("plan=").contains("names no model"));
        assert!(error("auto").contains("at least one"));
        assert!(error("plan=a,max=lots").contains("dollar amount"));
    }

    #[test]
    fn problems_are_named_so_a_bad_lineup_is_never_saved() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(dir.path());
        let mut bad = frugal();
        bad.name = "  ".into();
        bad.max_usd = Some(0.0);
        bad.stages.push(StageSpec {
            stage: "Plan".into(),
            ..Default::default()
        });
        let problems = bad.problems();
        assert_eq!(problems.len(), 3, "{problems:?}");
        let error = files.save(Scope::User, &bad).unwrap_err().to_string();
        assert!(
            error.contains("needs a name") && error.contains("listed twice"),
            "{error}"
        );
        assert!(files.list().is_empty());
    }

    #[test]
    fn a_projects_lineup_wins_over_the_users_of_the_same_name() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(dir.path());
        files.save(Scope::User, &frugal()).unwrap();
        files
            .save(Scope::User, &parse_inline("solo", "plan=fable").unwrap())
            .unwrap();
        let theirs = parse_inline("Frugal", "plan=team-planner,implement=team-coder").unwrap();
        files.save(Scope::Project, &theirs).unwrap();

        let listed = files.list();
        let names: Vec<(&str, Scope)> = listed
            .iter()
            .map(|e| (e.lineup.name.as_str(), e.scope))
            .collect();
        assert_eq!(names, [("Frugal", Scope::Project), ("solo", Scope::User)]);
        assert_eq!(
            files.find("FRUGAL").unwrap().seat(Stage::Plan, "c").model,
            "team-planner"
        );

        // Removing the project's copy uncovers the user's.
        assert!(files.remove(Scope::Project, "frugal").unwrap());
        assert!(!files.remove(Scope::Project, "frugal").unwrap());
        assert_eq!(
            files.find("frugal").unwrap().seat(Stage::Plan, "c").model,
            "fable"
        );
    }

    #[test]
    fn saving_replaces_by_name_and_the_file_round_trips_unknown_stages() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(dir.path());
        let mut lineup = frugal();
        lineup.stages.push(StageSpec {
            stage: "document".into(),
            model: Some("scribe".into()),
            prompt: Some("Update the docs.".into()),
            ..Default::default()
        });
        files.save(Scope::User, &lineup).unwrap();
        lineup.auto = true;
        files.save(Scope::User, &lineup).unwrap();

        let saved = files.list();
        assert_eq!(saved.len(), 1);
        assert!(saved[0].lineup.auto);
        // A stage this release can't run is kept, and never resolved.
        assert_eq!(saved[0].lineup.stages.last().unwrap().stage, "document");
        assert!(saved[0].lineup.problems().is_empty());

        // The file holds only what was chosen: no nulls, no defaults.
        let raw = std::fs::read_to_string(files.user.as_ref().unwrap()).unwrap();
        assert!(!raw.contains("null"), "{raw}");
        assert!(!raw.contains("max_usd"), "{raw}");
    }

    #[test]
    fn a_chat_runs_an_unsaved_lineup_from_its_own_copy_and_follows_saved_edits() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(dir.path());
        let mut chat = ChatLineup::new(frugal(), "chat-model");
        assert_eq!(chat.stage, Stage::Implement);
        assert_eq!(chat.current_seat().model, "flash");

        // Nothing saved under that name: the copy stands.
        chat.refresh(&files);
        assert_eq!(chat.seat(Stage::Plan).model, "fable");

        // Saved and then edited: the chat follows at its next stage change.
        let mut edited = frugal();
        edited.set_model(Stage::Plan, Some("bigger".into()));
        files.save(Scope::User, &edited).unwrap();
        chat.refresh(&files);
        assert_eq!(chat.seat(Stage::Plan).model, "bigger");

        let json = serde_json::to_string(&chat).unwrap();
        assert_eq!(serde_json::from_str::<ChatLineup>(&json).unwrap(), chat);
    }

    #[test]
    fn a_chat_plans_in_plan_mode_fixes_once_after_a_review_and_otherwise_implements() {
        let mut chat = ChatLineup::new(frugal(), "chat-model");
        let turn = chat.next_turn(false);
        assert_eq!(turn.stage, Stage::Implement);
        assert!(
            turn.check_for_plan,
            "a different planner is worth asking about"
        );

        // Plan mode wins, and a prompt already being planned isn't checked.
        let turn = chat.next_turn(true);
        assert_eq!((turn.stage, turn.check_for_plan), (Stage::Plan, false));

        // An approved plan runs on implement without being re-classified,
        // and only that one turn is exempt.
        chat.plan_approved = true;
        let turn = chat.next_turn(false);
        assert_eq!((turn.stage, turn.check_for_plan), (Stage::Implement, false));
        assert!(chat.next_turn(false).check_for_plan);

        // After a review: exactly one fix turn, then back to implement.
        chat.review_found_problems();
        assert_eq!(chat.next_turn(false).stage, Stage::Fix);
        chat.stage = Stage::Fix;
        assert_eq!(chat.next_turn(false).stage, Stage::Implement);
    }

    #[test]
    fn the_plan_check_is_skipped_when_planning_would_use_the_same_model() {
        let same = parse_inline("reviewed", "implement=flash,review=astra").unwrap();
        let mut chat = ChatLineup::new(same, "chat-model");
        assert!(!chat.next_turn(false).check_for_plan);
    }

    #[test]
    fn a_blank_lineup_lists_every_stage_and_changes_nothing() {
        let blank = Lineup::blank("new");
        assert_eq!(blank.stages.len(), 5);
        for stage in Stage::ALL {
            assert_eq!(blank.seat(stage, "chat").model, "chat");
        }
        assert_eq!(blank.summary(), "every stage on the chat's model");
    }
}
