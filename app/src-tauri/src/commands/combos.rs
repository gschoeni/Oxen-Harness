//! Combos: named sets of stage models (plan, implement, review, verify,
//! fix). A thin shell over `harness_host::combo`, which the HTTP server
//! shares: listing and saving combos, putting a chat on one, moving it
//! between stages, plan mode, and the spend-by-stage report.

use harness_host::combo::ComboChoice;
use harness_protocol::{ApprovedPlan, SessionInfo, UsageReport};
use harness_runtime::combos::{Entry, Combo, Scope};
use tauri::State;

use crate::state::AppState;

/// Every combo the chat can pick: the user's, then its project's. Fails,
/// naming the file, when a combos file can't be parsed.
#[tauri::command]
pub(crate) fn list_combos(
    state: State<'_, AppState>,
    session: String,
) -> Result<Vec<Entry>, String> {
    state.combos(&session)
}

/// Save a combo (for the user, or with `scope: "project"` in the chat's
/// repository) and return the refreshed list.
#[tauri::command]
pub(crate) fn save_combo(
    state: State<'_, AppState>,
    session: String,
    combo: Combo,
    scope: Option<Scope>,
) -> Result<Vec<Entry>, String> {
    state.save_combo(&session, scope.unwrap_or(Scope::User), &combo)
}

#[tauri::command]
pub(crate) async fn update_session_combo(
    state: State<'_, AppState>,
    session: String,
    scope: Scope,
    previous: Combo,
    combo: Combo,
) -> Result<(Vec<Entry>, SessionInfo), String> {
    state
        .update_session_combo(&session, scope, &previous, &combo)
        .await
}

/// Delete a saved combo and return the refreshed list. Chats already
/// running it keep their own copy.
#[tauri::command]
pub(crate) fn delete_combo(
    state: State<'_, AppState>,
    session: String,
    name: String,
    scope: Option<Scope>,
) -> Result<Vec<Entry>, String> {
    state.delete_combo(&session, scope.unwrap_or(Scope::User), &name)
}

/// Put a chat on a saved combo by `name`, or take it off its combo with
/// `name: null`. Like a model pick, a combo pick is what new chats start on.
#[tauri::command]
pub(crate) async fn set_session_combo(
    state: State<'_, AppState>,
    session: String,
    name: Option<String>,
) -> Result<SessionInfo, String> {
    let choice = match name {
        Some(name) => ComboChoice::Saved(name),
        None => ComboChoice::Off,
    };
    state.set_session_combo(&session, choice).await
}

/// Move a chat to a stage of its combo by hand.
#[tauri::command]
pub(crate) async fn set_session_stage(
    state: State<'_, AppState>,
    session: String,
    stage: String,
) -> Result<SessionInfo, String> {
    state.set_session_stage(&session, &stage).await
}

/// Turn plan mode on or off for a chat: on, the working tree is read-only
/// and the model researches and writes a plan.
#[tauri::command]
pub(crate) async fn set_plan_mode(
    state: State<'_, AppState>,
    session: String,
    on: bool,
) -> Result<SessionInfo, String> {
    state.set_plan_mode(&session, on).await
}

#[tauri::command]
pub(crate) async fn pending_plan(
    state: State<'_, AppState>,
    session: String,
) -> Result<Option<harness_protocol::PendingPlan>, String> {
    state.pending_plan(&session).await
}

/// Approve a chat's plan (the newest, or the one at `path` in its plans
/// directory). `text` is the plan as the user was shown it: if the file has
/// changed since, nothing is approved and the plan is offered again. The
/// returned prompt is what the client sends as the chat's next turn.
#[tauri::command]
pub(crate) async fn approve_plan(
    state: State<'_, AppState>,
    session: String,
    path: Option<String>,
    text: Option<String>,
) -> Result<ApprovedPlan, String> {
    state
        .approve_plan(&session, path.as_deref(), text.as_deref())
        .await
}

/// Spend from the usage ledger grouped `by` stage, model, combo, session,
/// day or kind: one chat and its subagents, or everything when `session` is
/// absent.
#[tauri::command]
pub(crate) fn usage_report(
    state: State<'_, AppState>,
    session: Option<String>,
    by: String,
) -> Result<UsageReport, String> {
    state.usage_report(session.as_deref(), &by)
}
