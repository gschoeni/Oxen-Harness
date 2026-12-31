//! Combos: named sets of stage models.
//!
//! One model doing everything is the expensive default. A combo says which
//! model plans, which implements, which reviews, which checks the review's
//! findings and which fixes them, so the costly model is paid only where its
//! judgement matters. A chat picks a combo where it would pick a model.
//!
//! Combos live in `~/.oxen-harness/combos.json` and, for ones a repository
//! wants to share, in `<project>/.oxen-harness/combos.json`. A name defined
//! in both resolves to the project's.
//!
//! This module owns the file format, the merge, and the rule for which model
//! a stage runs on. It knows nothing about clients or agents: hosts ask it
//! for a [`Seat`] and do the swap themselves.

use std::path::{Path, PathBuf};

use harness_config::{paths, write_versioned};
use serde::{Deserialize, Serialize};

use crate::RuntimeError;

/// Schema version for `combos.json`.
pub const SCHEMA_VERSION: u32 = 1;

/// Where a repository keeps the combos it shares.
pub const PROJECT_COMBOS_FILE: &str = ".oxen-harness/combos.json";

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

/// One stage of a combo, as written in the file. Every field but `stage`
/// is optional: an entry that names no model inherits one (see
/// [`Stage::inherits`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StageSpec {
    /// The stage's name. The built-in ones are [`Stage`]'s; any other name
    /// is kept on disk untouched so a hand-edited combo can carry stages a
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

/// The user-facing steps. Verify belongs to review, and fixing findings
/// requires both a review and permission to implement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<Stage>")]
pub struct Steps(Vec<Stage>);

impl Default for Steps {
    fn default() -> Self {
        Self(vec![Stage::Plan, Stage::Implement])
    }
}

impl TryFrom<Vec<Stage>> for Steps {
    type Error = String;

    fn try_from(stages: Vec<Stage>) -> Result<Self, String> {
        let ordered: Vec<_> = [Stage::Plan, Stage::Implement, Stage::Review]
            .into_iter()
            .filter(|s| stages.contains(s))
            .collect();
        if ordered.is_empty() || ordered.len() != stages.len() {
            return Err("choose one or more of plan, implement and review, each once".into());
        }
        Ok(Self(ordered))
    }
}

impl Steps {
    pub fn parse(value: &str) -> Result<Self, RuntimeError> {
        value
            .split(['+', ',', ' '])
            .filter(|v| !v.is_empty())
            .map(|v| {
                Stage::parse(v).ok_or_else(|| {
                    RuntimeError::Invalid(format!(
                        "unknown step `{v}`: choose plan, implement or review"
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()?
            .try_into()
            .map_err(RuntimeError::Invalid)
    }

    pub fn includes(&self, stage: Stage) -> bool {
        match stage {
            Stage::Verify => self.0.contains(&Stage::Review),
            Stage::Fix => self.reviews_changes(),
            _ => self.0.contains(&stage),
        }
    }

    pub fn joined(&self, separator: &str) -> String {
        self.0
            .iter()
            .map(|s| s.name())
            .collect::<Vec<_>>()
            .join(separator)
    }

    /// Only an implementing run can generate changes for automatic review.
    pub fn reviews_changes(&self) -> bool {
        self.includes(Stage::Implement) && self.includes(Stage::Review)
    }

    pub fn starting_stage(&self, locked: bool) -> Stage {
        if locked || (!self.includes(Stage::Implement) && self.includes(Stage::Plan)) {
            Stage::Plan
        } else if self.includes(Stage::Implement) {
            Stage::Implement
        } else {
            Stage::Review
        }
    }
}

/// A named set of stage models.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Combo {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default)]
    pub steps: Steps,
    /// Run enabled steps without stopping for approval: the plan is accepted
    /// as written, and review, verify and fix follow the implementation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
    /// Allow the utility model to skip planning on direct requests.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub smart_plan: bool,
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

impl Combo {
    /// Character limit shared by name suggestions and saved combos.
    pub const MAX_NAME_CHARS: usize = 40;

    /// A combo with every built-in stage listed and nothing chosen yet, so
    /// each stage starts out on the chat's model.
    pub fn blank(name: impl Into<String>) -> Self {
        Combo {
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

    /// Every distinct model the combo names, in stage order then utility.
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

    /// The combo in one line, for a picker row: each stage with a model of
    /// its own (`plan fable · implement flash · review astra`). Stages that
    /// inherit are left out, since the line would repeat a model.
    pub fn summary(&self) -> String {
        let parts: Vec<String> = Stage::ALL
            .into_iter()
            .filter(|stage| self.steps.includes(*stage))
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

    /// What is wrong with this combo, in words a person can act on. Empty
    /// when it is fine to save.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        let name = self.name.trim();
        if name.is_empty() {
            out.push("a combo needs a name".to_string());
        } else if name.chars().count() > Self::MAX_NAME_CHARS {
            out.push(format!(
                "a combo's name can be at most {} characters",
                Self::MAX_NAME_CHARS
            ));
        } else if name.contains(['=', ',']) || name.chars().any(char::is_control) {
            out.push("a combo's name can't contain `=`, `,` or control characters".to_string());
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

/// Parse a combo written on one line: `plan=a,implement=b,review=c`, with
/// the optional words `auto`, `smart` and `max=5`, and `smol=`/`summary=` for the
/// utility roles. What `--combo` takes when no saved combo has that name,
/// and what `/combo new NAME …` takes.
pub fn parse_inline(name: &str, spec: &str) -> Result<Combo, RuntimeError> {
    let mut combo = Combo {
        name: name.trim().to_string(),
        ..Default::default()
    };
    let mut steps = None;
    let invalid = |msg: String| RuntimeError::Invalid(msg);
    for part in spec
        .split([',', ' '])
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        if part.eq_ignore_ascii_case("smart") {
            combo.smart_plan = true;
            continue;
        }
        if part.eq_ignore_ascii_case("auto") {
            combo.auto = true;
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
            "steps" => steps = Some(Steps::parse(value)?),
            "max" | "max_usd" => {
                let cap: f64 = value
                    .trim_start_matches('$')
                    .parse()
                    .map_err(|_| invalid(format!("`{value}` isn't a dollar amount")))?;
                combo.max_usd = Some(cap);
            }
            "smol" => combo.utility.smol = Some(value.to_string()),
            "summary" => combo.utility.summary = Some(value.to_string()),
            other => match Stage::parse(other) {
                Some(stage) => combo.set_model(stage, Some(value.to_string())),
                None => {
                    return Err(invalid(format!(
                        "`{key}` isn't a stage; stages are plan, implement, review, verify, fix"
                    )))
                }
            },
        }
    }
    if combo.stages.is_empty() {
        return Err(invalid(
            "a combo needs at least one `stage=model`, e.g. plan=MODEL,implement=MODEL".into(),
        ));
    }
    // Naming a reviewer inline is itself an opt-in, unless steps override it.
    if let Some(steps) = steps {
        combo.steps = steps;
    } else if combo.spec(Stage::Review).is_some() {
        combo.steps.0.push(Stage::Review);
    }
    combo.check()?;
    Ok(combo)
}

/// Where a combo is saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// `~/.oxen-harness/combos.json`: follows the user between projects.
    User,
    /// `<project>/.oxen-harness/combos.json`: travels with the repository.
    Project,
}

/// A combo and where it came from.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    #[serde(flatten)]
    pub combo: Combo,
    pub scope: Scope,
}

/// The file's shape.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CombosFile {
    #[serde(default)]
    combos: Vec<Combo>,
}

/// The two files a workspace's combos come from. Explicit, so the merge is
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
            user: paths::base_dir().ok().map(|dir| dir.join("combos.json")),
            project: workspace.map(|root| root.join(PROJECT_COMBOS_FILE)),
            snapshot: true,
        }
    }

    fn path(&self, scope: Scope) -> Result<&Path, RuntimeError> {
        match scope {
            Scope::User => self.user.as_deref().ok_or_else(|| {
                RuntimeError::Invalid("no home directory to save a combo in".into())
            }),
            Scope::Project => self.project.as_deref().ok_or_else(|| {
                RuntimeError::Invalid("no project is open to save a combo in".into())
            }),
        }
    }

    /// The combos saved in `scope`. A file that isn't there is an empty
    /// list; one that is there but can't be parsed is an error, so nothing
    /// ever saves over combos it failed to read.
    fn read(&self, scope: Scope) -> Result<Vec<Combo>, RuntimeError> {
        let Ok(path) = self.path(scope) else {
            return Ok(Vec::new());
        };
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => {
                return Err(RuntimeError::Invalid(format!(
                    "can't read {}: {e}",
                    path.display()
                )))
            }
        };
        let unreadable = |e: serde_json::Error| {
            RuntimeError::Invalid(format!(
                "{} isn't a valid combos file ({e}); fix or remove it",
                path.display()
            ))
        };
        let value: serde_json::Value = serde_json::from_str(&text).map_err(unreadable)?;
        // The versioned envelope is flat today; an older nested one reads too.
        let combos = value
            .get("combos")
            .or_else(|| value.get("data").and_then(|data| data.get("combos")));
        match combos {
            Some(combos) => serde_json::from_value(combos.clone()).map_err(unreadable),
            None => Ok(Vec::new()),
        }
    }

    /// What is wrong with the combo files, one line per unreadable file.
    /// Empty when both read. [`Self::list`] leaves an unreadable file's
    /// combos out; this is how a front end says why.
    pub fn problems(&self) -> Vec<String> {
        [Scope::User, Scope::Project]
            .into_iter()
            .filter_map(|scope| self.read(scope).err())
            .map(|e| e.to_string())
            .collect()
    }

    /// Every combo for this workspace, the user's first then the project's.
    /// A name in both resolves to the project's entry, in the user's slot.
    pub fn list(&self) -> Vec<Entry> {
        let mut out: Vec<Entry> = Vec::new();
        for scope in [Scope::User, Scope::Project] {
            for combo in self.read(scope).unwrap_or_default() {
                if combo.name.trim().is_empty() {
                    continue;
                }
                let entry = Entry { combo, scope };
                match out
                    .iter_mut()
                    .find(|e| same_name(&e.combo.name, &entry.combo.name))
                {
                    Some(existing) => *existing = entry,
                    None => out.push(entry),
                }
            }
        }
        out
    }

    /// The combo called `name` (case ignored), if one is saved.
    pub fn find(&self, name: &str) -> Option<Combo> {
        self.list()
            .into_iter()
            .find(|e| same_name(&e.combo.name, name))
            .map(|e| e.combo)
    }

    /// Save `combo` in `scope`, replacing one of the same name there.
    pub fn save(&self, scope: Scope, combo: &Combo) -> Result<(), RuntimeError> {
        combo.check()?;
        let path = self.path(scope)?;
        let mut combos = self.read(scope)?;
        match combos.iter_mut().find(|l| same_name(&l.name, &combo.name)) {
            Some(existing) => *existing = combo.clone(),
            None => combos.push(combo.clone()),
        }
        self.write(
            scope,
            path,
            combos,
            &format!("combo: save {}", combo.name.trim()),
        )
    }

    /// Replace the exact entry the editor opened. A rename is one write,
    /// never an upsert followed by deletion of the old name.
    pub fn replace(
        &self,
        scope: Scope,
        previous: &Combo,
        next: &Combo,
    ) -> Result<(), RuntimeError> {
        next.check()?;
        let path = self.path(scope)?;
        let mut combos = self.read(scope)?;
        let other = match scope {
            Scope::User => Scope::Project,
            Scope::Project => Scope::User,
        };
        if !same_name(&previous.name, &next.name)
            && combos
                .iter()
                .chain(self.read(other)?.iter())
                .any(|c| same_name(&c.name, &next.name))
        {
            return Err(RuntimeError::Invalid(format!(
                "A combo named ‘{}’ already exists.",
                next.name
            )));
        }
        let entry = combos.iter_mut().find(|c| *c == previous).ok_or_else(|| {
            RuntimeError::Invalid(format!(
                "‘{}’ changed or was removed. Reopen combo options to reload.",
                previous.name
            ))
        })?;
        *entry = next.clone();
        self.write(scope, path, combos, &format!("combo: edit {}", next.name))
    }

    /// Delete the combo called `name` from `scope`. `false` when that scope
    /// has no such combo.
    pub fn remove(&self, scope: Scope, name: &str) -> Result<bool, RuntimeError> {
        let path = self.path(scope)?;
        let mut combos = self.read(scope)?;
        let before = combos.len();
        combos.retain(|l| !same_name(&l.name, name));
        if combos.len() == before {
            return Ok(false);
        }
        self.write(
            scope,
            path,
            combos,
            &format!("combo: remove {}", name.trim()),
        )?;
        Ok(true)
    }

    fn write(
        &self,
        scope: Scope,
        path: &Path,
        combos: Vec<Combo>,
        message: &str,
    ) -> Result<(), RuntimeError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        write_versioned(path, SCHEMA_VERSION, &CombosFile { combos })?;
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

/// A chat's combo, kept in its `session_state` so a resumed chat picks up
/// at the stage it left.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatCombo {
    /// The combo as it was when chosen. A saved combo of the same name
    /// replaces it at each stage change, so edits reach a running chat; an
    /// unsaved one (`--combo plan=…`) runs from this copy.
    pub combo: Combo,
    /// The stage the chat is in.
    pub stage: Stage,
    /// The model the chat was on when the combo was chosen: what
    /// `Implement` runs on when the combo names no model for it, and what
    /// the chat returns to when the combo is turned off.
    pub base_model: String,
    /// The next turn fixes review findings, then the chat returns to
    /// `Implement`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fix_next: bool,
    /// The next turn runs an approved plan: it must not be sent back through
    /// the plan check.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plan_approved: bool,
    /// Whether the combo was picked from the saved ones. Only then does a
    /// saved combo of the same name replace this copy: an unsaved combo
    /// that happens to share a saved one's name must keep running as given.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub saved: bool,
}

/// The prompt of the one fix turn an unattended run makes after a review
/// found problems.
pub const AUTO_FIX_PROMPT: &str = "Fix every finding in the review above that is marked \
    CONFIRMED. For a finding marked PLAUSIBLE, check it against the code first and fix it only if \
    it is real. When you are done, say which findings you fixed, which you left and why, and how \
    you checked each fix.";

/// What a run with nobody to approve a plan tells the model when plan mode
/// ended with no plan on disk.
pub const NO_PLAN_PROMPT: &str = "No plan file was written, and nobody is here to approve one. \
    Carry out the task now, following the approach you just described.";

/// How a turn ended, as far as what should follow it is concerned.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TurnEnd {
    /// The turn was stopped: by the user, a budget, or a loop guard.
    pub cut_short: bool,
    /// The tree is still held read-only for planning.
    pub plan_mode: bool,
    /// The turn left a new plan file on disk.
    pub wrote_plan: bool,
    /// The turn changed the working tree.
    pub changed_tree: bool,
    /// A review has already run for this user message.
    pub reviewed: bool,
    /// Nobody is there to ask (a headless run): act as an auto combo would.
    pub unattended: bool,
}

/// What follows a turn (see [`follow_up`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Follow {
    /// Nothing: wait for the user.
    Wait,
    /// A plan is ready. `approve` says whether to approve and run it now
    /// (an auto combo, an unattended run) or to offer it to the user.
    PlanReady { approve: bool },
    /// An auto run is in plan mode and the turn wrote no plan to approve.
    PlanMissing,
    /// Review what the turn changed.
    Review,
}

/// Decide what follows a finished turn. The one rule every front end runs:
///
/// - A turn that was cut short is followed by nothing. Stopping a run must
///   stop it.
/// - In plan mode, a new plan is offered, or approved when nobody is asked.
/// - Otherwise an auto run reviews what an implementing turn changed, once
///   per user message. The fix turn that may follow is on the fix stage, so
///   it is never reviewed again.
///
/// Spending caps are the caller's to check before it acts on the answer.
pub fn follow_up(chat: Option<&ChatCombo>, end: TurnEnd) -> Follow {
    if end.cut_short {
        return Follow::Wait;
    }
    let auto = end.unattended || chat.is_some_and(|chat| chat.combo.auto);
    let implement = chat.is_some_and(|c| c.combo.steps.includes(Stage::Implement));
    if end.plan_mode {
        return match (end.wrote_plan, auto) {
            (true, approve) => Follow::PlanReady {
                // Only a combo has an implementing stage to hand the plan to.
                approve: approve && implement,
            },
            (false, true) if implement => Follow::PlanMissing,
            (false, _) => Follow::Wait,
        };
    }
    match chat {
        Some(chat)
            if auto
                && chat.combo.steps.reviews_changes()
                && !end.reviewed
                && end.changed_tree
                && chat.stage == Stage::Implement =>
        {
            Follow::Review
        }
        _ => Follow::Wait,
    }
}

/// What a chat's combo decides for one turn (see [`ChatCombo::next_turn`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnPlan {
    pub stage: Stage,
    /// Ask the utility model whether this prompt should be planned first.
    pub check_for_plan: bool,
}

impl ChatCombo {
    pub fn new(combo: Combo, base_model: impl Into<String>, saved: bool) -> Self {
        ChatCombo {
            stage: combo.steps.starting_stage(false),
            combo,
            base_model: base_model.into(),
            fix_next: false,
            plan_approved: false,
            saved,
        }
    }

    /// What `stage` runs on in this chat.
    pub fn seat(&self, stage: Stage) -> Seat {
        self.combo.seat(stage, &self.base_model)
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
    /// - New prompts start with Plan when enabled. Smart planning can
    ///   skip it, and an approved plan goes directly to implementation.
    pub fn next_turn(&mut self, plan_mode: bool) -> TurnPlan {
        let fix = std::mem::take(&mut self.fix_next);
        let approved = std::mem::take(&mut self.plan_approved);
        let stage = if plan_mode {
            Stage::Plan
        } else if fix && self.stage == Stage::Fix && self.combo.steps.includes(Stage::Fix) {
            Stage::Fix
        } else if !approved && !self.combo.smart_plan && self.combo.steps.includes(Stage::Plan) {
            Stage::Plan
        } else {
            self.combo.steps.starting_stage(false)
        };
        TurnPlan {
            stage,
            check_for_plan: self.combo.smart_plan
                && stage == Stage::Implement
                && self.combo.steps.includes(Stage::Plan)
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

    /// Take the saved combo of the same name, if this chat's combo was a
    /// saved one and there still is one.
    pub fn refresh(&mut self, files: &Files) {
        if !self.saved {
            return;
        }
        if let Some(saved) = files.find(&self.combo.name) {
            self.combo = saved;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(dir: &Path) -> Files {
        Files {
            user: Some(dir.join("home/combos.json")),
            project: Some(dir.join("repo").join(PROJECT_COMBOS_FILE)),
            snapshot: false,
        }
    }

    #[test]
    fn default_combo_skips_review_even_unattended() {
        let combo = parse_inline("simple", "plan=a,implement=b,auto").unwrap();
        let chat = ChatCombo::new(combo, "base", false);
        assert_eq!(
            follow_up(
                Some(&chat),
                TurnEnd {
                    changed_tree: true,
                    unattended: true,
                    ..Default::default()
                }
            ),
            Follow::Wait
        );
    }

    #[test]
    fn steps_override_stored_models_and_survive_reopening() {
        for (steps, stage) in [
            ("plan", Stage::Plan),
            ("implement", Stage::Implement),
            ("review", Stage::Review),
        ] {
            let combo = parse_inline(
                "single",
                &format!("steps={steps},plan=a,implement=b,review=c,auto"),
            )
            .unwrap();
            let mut chat = ChatCombo::new(
                serde_json::from_str(&serde_json::to_string(&combo).unwrap()).unwrap(),
                "base",
                true,
            );
            let turn = chat.next_turn(false);
            assert_eq!(turn.stage, stage);
            assert!(!turn.check_for_plan);
            assert_eq!(
                follow_up(
                    Some(&chat),
                    TurnEnd {
                        changed_tree: true,
                        ..Default::default()
                    }
                ),
                Follow::Wait
            );
            if stage == Stage::Plan {
                for wrote_plan in [true, false] {
                    let end = TurnEnd {
                        plan_mode: true,
                        wrote_plan,
                        unattended: true,
                        ..Default::default()
                    };
                    assert_eq!(
                        follow_up(Some(&chat), end),
                        if wrote_plan {
                            Follow::PlanReady { approve: false }
                        } else {
                            Follow::Wait
                        }
                    );
                }
            }
        }
        assert!(parse_inline("bad", "implement=a,steps=fix").is_err());
    }

    fn frugal() -> Combo {
        parse_inline("frugal", "plan=fable,implement=flash,review=astra").unwrap()
    }

    #[test]
    fn a_stage_with_no_model_takes_its_parents_seat() {
        let combo = frugal();
        let seat = |stage| combo.seat(stage, "chat-model").model;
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
        let combo = parse_inline("planner", "plan=fable").unwrap();
        assert_eq!(
            combo.seat(Stage::Implement, "chat-model").model,
            "chat-model"
        );
        assert_eq!(combo.seat(Stage::Fix, "chat-model").model, "chat-model");
        assert_eq!(combo.seat(Stage::Verify, "chat-model").model, "chat-model");
        assert_eq!(combo.seat(Stage::Plan, "chat-model").model, "fable");
    }

    #[test]
    fn effort_and_tier_follow_the_model_unless_the_stage_sets_its_own() {
        let mut combo = frugal();
        let review = combo
            .stages
            .iter_mut()
            .find(|s| s.stage == "review")
            .unwrap();
        review.effort = Some("high".into());
        review.tier = Some("ultrafast".into());
        // Verify inherits the review seat whole…
        let verify = combo.seat(Stage::Verify, "c");
        assert_eq!(
            (verify.effort.as_deref(), verify.tier.as_deref()),
            (Some("high"), Some("ultrafast"))
        );
        // …until it says otherwise, and an effort alone keeps the model.
        combo.stages.push(StageSpec {
            stage: "verify".into(),
            effort: Some("low".into()),
            ..Default::default()
        });
        let verify = combo.seat(Stage::Verify, "c");
        assert_eq!(verify.model, "astra");
        assert_eq!(verify.effort.as_deref(), Some("low"));
        // A stage with its own model starts clean: no borrowed effort.
        combo.set_model(Stage::Verify, Some("flash".into()));
        let verify = combo.seat(Stage::Verify, "c");
        assert_eq!((verify.model.as_str(), verify.tier), ("flash", None));
        assert_eq!(verify.effort.as_deref(), Some("low"));
    }

    #[test]
    fn setting_a_model_keeps_stages_in_running_order_and_drops_a_stale_tier() {
        let mut combo = Combo {
            name: "x".into(),
            ..Default::default()
        };
        combo.set_model(Stage::Fix, Some("flash".into()));
        combo.set_model(Stage::Plan, Some("fable".into()));
        combo.set_model(Stage::Review, Some("astra".into()));
        let order: Vec<&str> = combo.stages.iter().map(|s| s.stage.as_str()).collect();
        assert_eq!(order, ["plan", "review", "fix"]);

        combo.stages[0].tier = Some("ultrafast".into());
        combo.set_model(Stage::Plan, Some("fable".into()));
        assert_eq!(combo.stages[0].tier.as_deref(), Some("ultrafast"));
        combo.set_model(Stage::Plan, Some("other".into()));
        assert_eq!(combo.stages[0].tier, None);
        combo.set_model(Stage::Plan, None);
        assert_eq!(combo.seat(Stage::Plan, "chat").model, "chat");
    }

    #[test]
    fn the_one_line_form_reads_stages_roles_and_run_options() {
        let combo = parse_inline(
            "night",
            "plan=fable, implement=flash review=astra smol=flash auto max=$7.50",
        )
        .unwrap();
        assert!(combo.auto);
        assert_eq!(combo.max_usd, Some(7.5));
        assert_eq!(combo.utility.smol.as_deref(), Some("flash"));
        assert_eq!(combo.models(), ["fable", "flash", "astra"]);
        assert_eq!(
            combo.summary(),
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
    fn problems_are_named_so_a_bad_combo_is_never_saved() {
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
    fn a_projects_combo_wins_over_the_users_of_the_same_name() {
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
            .map(|e| (e.combo.name.as_str(), e.scope))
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
    fn editing_replaces_in_place_and_rejects_stale_or_conflicting_names() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(dir.path());
        let original = frugal();
        let mut edited = original.clone();
        files.save(Scope::User, &original).unwrap();
        for (scope, name) in [(Scope::User, "solo"), (Scope::Project, "team")] {
            files
                .save(scope, &parse_inline(name, "implement=coder").unwrap())
                .unwrap();
            edited.name = name.to_uppercase();
            assert!(files.replace(Scope::User, &original, &edited).is_err());
            assert_eq!(files.find("frugal"), Some(original.clone()));
        }
        edited.name = "Frugal".into();
        files.replace(Scope::User, &original, &edited).unwrap();
        assert!(files.replace(Scope::User, &original, &edited).is_err());
        let mut renamed = edited.clone();
        renamed.name = "new".into();
        files.replace(Scope::User, &edited, &renamed).unwrap();
        assert!(files.find("frugal").is_none());
        assert_eq!(files.list()[0].combo, renamed);
        assert_eq!(files.list().len(), 3);
    }

    #[test]
    fn saving_replaces_by_name_and_the_file_round_trips_unknown_stages() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(dir.path());
        let mut combo = frugal();
        combo.stages.push(StageSpec {
            stage: "document".into(),
            model: Some("scribe".into()),
            prompt: Some("Update the docs.".into()),
            ..Default::default()
        });
        files.save(Scope::User, &combo).unwrap();
        combo.auto = true;
        files.save(Scope::User, &combo).unwrap();

        let saved = files.list();
        assert_eq!(saved.len(), 1);
        assert!(saved[0].combo.auto);
        // A stage this release can't run is kept, and never resolved.
        assert_eq!(saved[0].combo.stages.last().unwrap().stage, "document");
        assert!(saved[0].combo.problems().is_empty());

        // The file holds only what was chosen: no nulls, no defaults.
        let raw = std::fs::read_to_string(files.user.as_ref().unwrap()).unwrap();
        assert!(!raw.contains("null"), "{raw}");
        assert!(!raw.contains("max_usd"), "{raw}");
    }

    #[test]
    fn a_chat_runs_an_unsaved_combo_from_its_own_copy_and_follows_saved_edits() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(dir.path());
        let mut chat = ChatCombo::new(frugal(), "chat-model", true);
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

        // An unsaved combo that only shares the name keeps running as given.
        let mut inline = ChatCombo::new(frugal(), "chat-model", false);
        inline.refresh(&files);
        assert_eq!(inline.seat(Stage::Plan).model, "fable");

        let json = serde_json::to_string(&chat).unwrap();
        assert_eq!(serde_json::from_str::<ChatCombo>(&json).unwrap(), chat);
    }

    #[test]
    fn checked_plan_runs_even_on_the_same_model_except_for_approved_and_fix_turns() {
        let combo = parse_inline("pair", "implement=coder,review=critic").unwrap();
        let mut chat = ChatCombo::new(combo, "chat-model", true);
        let turn = chat.next_turn(false);
        assert_eq!((turn.stage, turn.check_for_plan), (Stage::Plan, false));
        chat.plan_approved = true;
        assert_eq!(chat.next_turn(false).stage, Stage::Implement);
        chat.review_found_problems();
        assert_eq!(chat.next_turn(false).stage, Stage::Fix);
        assert_eq!(chat.next_turn(false).stage, Stage::Plan);
    }

    #[test]
    fn a_chat_plans_in_plan_mode_fixes_once_after_a_review_and_otherwise_implements() {
        let mut chat = ChatCombo::new(frugal(), "chat-model", true);
        chat.combo.smart_plan = true;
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
        let same = parse_inline("reviewed", "implement=flash,review=astra,smart").unwrap();
        let mut chat = ChatCombo::new(same, "chat-model", false);
        assert!(!chat.next_turn(false).check_for_plan);
    }

    #[test]
    fn a_file_that_cant_be_parsed_is_reported_and_never_saved_over() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(dir.path());
        files.save(Scope::User, &frugal()).unwrap();
        let path = files.user.clone().unwrap();
        // A hand edit gone wrong: a dollar amount as a string.
        let broken = std::fs::read_to_string(&path).unwrap().replace(
            "\"name\": \"frugal\"",
            "\"name\": \"frugal\", \"max_usd\": \"5\"",
        );
        std::fs::write(&path, &broken).unwrap();

        assert!(files.list().is_empty(), "nothing half-read is offered");
        let problems = files.problems();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains("isn't a valid combos file"),
            "{problems:?}"
        );

        // Saving or removing must not replace what couldn't be read.
        let other = parse_inline("other", "plan=fable").unwrap();
        assert!(files.save(Scope::User, &other).is_err());
        assert!(files.remove(Scope::User, "frugal").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);

        // The project's file is unaffected by the user's being broken.
        files.save(Scope::Project, &other).unwrap();
        assert_eq!(files.list().len(), 1);
    }

    #[test]
    fn what_follows_a_turn() {
        let gated = ChatCombo::new(frugal(), "chat-model", true);
        let mut auto = gated.clone();
        auto.combo.auto = true;
        let changed = TurnEnd {
            changed_tree: true,
            ..Default::default()
        };

        // A gated combo never acts by itself; an auto one reviews once.
        assert_eq!(follow_up(Some(&gated), changed), Follow::Wait);
        assert_eq!(follow_up(Some(&auto), changed), Follow::Review);
        assert_eq!(
            follow_up(
                Some(&auto),
                TurnEnd {
                    reviewed: true,
                    ..changed
                }
            ),
            Follow::Wait
        );
        assert_eq!(follow_up(Some(&auto), TurnEnd::default()), Follow::Wait);
        // A headless run has nobody to ask, whatever the combo says.
        assert_eq!(
            follow_up(
                Some(&gated),
                TurnEnd {
                    unattended: true,
                    ..changed
                }
            ),
            Follow::Review
        );
        // The fix turn's own changes are not reviewed again.
        let mut fixing = auto.clone();
        fixing.stage = Stage::Fix;
        assert_eq!(follow_up(Some(&fixing), changed), Follow::Wait);

        // Stopping a turn stops the run, whatever it left behind.
        for end in [
            TurnEnd {
                cut_short: true,
                ..changed
            },
            TurnEnd {
                cut_short: true,
                plan_mode: true,
                wrote_plan: true,
                ..Default::default()
            },
        ] {
            assert_eq!(follow_up(Some(&auto), end), Follow::Wait);
        }

        // Plan mode: a new plan is offered, or approved when nobody is asked.
        let planned = TurnEnd {
            plan_mode: true,
            wrote_plan: true,
            ..Default::default()
        };
        assert_eq!(
            follow_up(Some(&gated), planned),
            Follow::PlanReady { approve: false }
        );
        assert_eq!(
            follow_up(Some(&auto), planned),
            Follow::PlanReady { approve: true }
        );
        // A chat with no combo still gets its plan offered.
        assert_eq!(
            follow_up(None, planned),
            Follow::PlanReady { approve: false }
        );
        // No plan written: an auto run says so instead of stalling silently.
        let empty = TurnEnd {
            plan_mode: true,
            ..Default::default()
        };
        assert_eq!(follow_up(Some(&auto), empty), Follow::PlanMissing);
        assert_eq!(follow_up(Some(&gated), empty), Follow::Wait);
        assert_eq!(follow_up(None, empty), Follow::Wait);
    }

    #[test]
    fn a_blank_combo_lists_every_stage_and_changes_nothing() {
        let blank = Combo::blank("new");
        assert_eq!(blank.stages.len(), 5);
        for stage in Stage::ALL {
            assert_eq!(blank.seat(stage, "chat").model, "chat");
        }
        assert_eq!(blank.summary(), "every stage on the chat's model");
    }
}
