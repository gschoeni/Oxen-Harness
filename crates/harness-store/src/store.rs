//! SQLite-backed history store.

use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use rusqlite_migration::{Migrations, M};
use serde::de::DeserializeOwned;
use serde::Serialize;

/// The ordered schema migrations. Released steps are frozen: users' databases
/// have already run them, so a schema change is always a new step at the end
/// (`released_migrations_are_frozen` checks this). The on-disk `user_version` records how many
/// have run, so each opens cleanly whether the database is brand-new, was
/// created before versioning existed, or is already current.
fn migrations() -> Migrations<'static> {
    Migrations::new(vec![
        // M1 — the original schema, verbatim. `IF NOT EXISTS` makes it a no-op
        // against databases created before migrations were introduced (their
        // `user_version` is still 0 but the tables already exist), so they adopt
        // the chain without error.
        M::up(
            "CREATE TABLE IF NOT EXISTS sessions (
                 id          TEXT PRIMARY KEY,
                 workspace   TEXT NOT NULL,
                 model       TEXT NOT NULL,
                 created_at  INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS messages (
                 id          INTEGER PRIMARY KEY AUTOINCREMENT,
                 session_id  TEXT NOT NULL REFERENCES sessions(id),
                 seq         INTEGER NOT NULL,
                 role        TEXT NOT NULL,
                 content     TEXT,
                 raw_json    TEXT NOT NULL,
                 created_at  INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_messages_session
                 ON messages(session_id, seq);",
        ),
        // M2 — enforce one row per (session_id, seq) and record the runtime a
        // session was created under so resuming it stays unambiguous. The unique
        // index supersedes the plain lookup index from M1. New columns default
        // to empty/NULL, so existing rows migrate without backfill.
        M::up(
            "DROP INDEX IF EXISTS idx_messages_session;
             CREATE UNIQUE INDEX IF NOT EXISTS idx_messages_session_seq
                 ON messages(session_id, seq);
             ALTER TABLE sessions ADD COLUMN provider TEXT NOT NULL DEFAULT '';
             ALTER TABLE sessions ADD COLUMN base_url TEXT NOT NULL DEFAULT '';
             ALTER TABLE sessions ADD COLUMN mode TEXT NOT NULL DEFAULT '';
             ALTER TABLE sessions ADD COLUMN context_window INTEGER;
             ALTER TABLE sessions ADD COLUMN system_prompt_version TEXT NOT NULL DEFAULT '';
             ALTER TABLE sessions ADD COLUMN theme TEXT NOT NULL DEFAULT '';
             ALTER TABLE sessions ADD COLUMN transcript_version INTEGER NOT NULL DEFAULT 1;",
        ),
        // M3 — an app-wide key/value counter table for cheap running aggregates
        // (e.g. all-time total tokens used), so we never rescan every transcript.
        M::up(
            "CREATE TABLE IF NOT EXISTS app_meta (
                 key    TEXT PRIMARY KEY,
                 value  INTEGER NOT NULL
             );",
        ),
        // M4 — a per-session training-data review status: '' = unreviewed,
        // 'kept' = include in the fine-tuning dataset, 'rejected' = exclude.
        // Defaults to '' so every existing chat starts unreviewed.
        M::up("ALTER TABLE sessions ADD COLUMN review_status TEXT NOT NULL DEFAULT '';"),
        // M5 — timestamped per-model usage accounting, one row per model call.
        // Keeping events (rather than only lifetime counters) supports daily
        // and yearly reporting without reconstructing usage from transcripts.
        // Dollar estimates
        // are derived from the current Oxen catalog when presented; keeping the
        // observed provider usage separate from mutable pricing avoids silently
        // recording an unavailable catalog lookup as a real $0 charge.
        M::up(
            "CREATE TABLE IF NOT EXISTS usage_events (
                 id                INTEGER PRIMARY KEY AUTOINCREMENT,
                 model             TEXT NOT NULL,
                 source            TEXT NOT NULL,
                 prompt_tokens     INTEGER NOT NULL,
                 completion_tokens INTEGER NOT NULL,
                 created_at        INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_usage_events_created_at
                 ON usage_events(created_at);",
        ),
        // M6 — repair the first usage release, which stored aggregate rows in
        // `model_usage` while already claiming schema version 5. Preserve those
        // totals as events so the later daily usage queries have a real table.
        M::up_with_hook(
            "CREATE TABLE IF NOT EXISTS usage_events (
                 id                INTEGER PRIMARY KEY AUTOINCREMENT,
                 model             TEXT NOT NULL,
                 source            TEXT NOT NULL,
                 prompt_tokens     INTEGER NOT NULL,
                 completion_tokens INTEGER NOT NULL,
                 created_at        INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_usage_events_created_at
                 ON usage_events(created_at);",
            |tx| {
                let has_legacy_summary: bool = tx.query_row(
                    "SELECT EXISTS(
                         SELECT 1 FROM sqlite_master
                         WHERE type = 'table' AND name = 'model_usage'
                     )",
                    [],
                    |row| row.get(0),
                )?;
                if has_legacy_summary {
                    tx.execute(
                        "INSERT INTO usage_events
                             (model, source, prompt_tokens, completion_tokens, created_at)
                         SELECT model, 'unpriced', prompt_tokens, completion_tokens, updated_at
                         FROM model_usage",
                        [],
                    )?;
                    tx.execute("DROP TABLE model_usage", [])?;
                }
                Ok(())
            },
        ),
        // M7 — a compact active-context checkpoint. The messages table remains
        // verbatim; this projection lets a resumed agent avoid loading history
        // that was already summarized or pruned in memory.
        M::up(
            "CREATE TABLE IF NOT EXISTS context_snapshots (
                 session_id  TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
                 through_seq INTEGER NOT NULL,
                 raw_json    TEXT NOT NULL
             );",
        ),
        // M8 — per-call attribution and cache economics on the usage ledger:
        // which session and call kind spent the tokens, how many prompt tokens
        // were cache reads vs cache writes, wall-clock latency, and how many
        // transient retries preceded the successful call. Existing rows keep
        // empty/zero defaults (their detail was never captured).
        M::up(
            "ALTER TABLE usage_events ADD COLUMN session_id TEXT NOT NULL DEFAULT '';
             ALTER TABLE usage_events ADD COLUMN kind TEXT NOT NULL DEFAULT '';
             ALTER TABLE usage_events ADD COLUMN cached_prompt_tokens INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE usage_events ADD COLUMN cache_write_tokens INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE usage_events ADD COLUMN latency_ms INTEGER;
             ALTER TABLE usage_events ADD COLUMN retries INTEGER NOT NULL DEFAULT 0;
             CREATE INDEX IF NOT EXISTS idx_usage_events_session
                 ON usage_events(session_id);",
        ),
        // M9 — provenance for conversations imported from other tools' local
        // logs (Claude Code, Cursor). `source` names the tool ('' = native
        // chat); `source_ref` is the tool's own conversation id, unique per
        // source so a rescan can dedup instead of re-importing.
        M::up(
            "ALTER TABLE sessions ADD COLUMN source TEXT NOT NULL DEFAULT '';
             ALTER TABLE sessions ADD COLUMN source_ref TEXT NOT NULL DEFAULT '';
             CREATE UNIQUE INDEX IF NOT EXISTS idx_sessions_source_ref
                 ON sessions(source, source_ref) WHERE source_ref != '';",
        ),
        // M10 — small durable agent projections that are neither transcript
        // messages nor app-wide settings. Stream-rule repeat history is the
        // first consumer: a cold resume must remember which once-per-session
        // reminders already fired.
        M::up(
            "CREATE TABLE IF NOT EXISTS session_state (
                 session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                 key        TEXT NOT NULL,
                 raw_json   TEXT NOT NULL,
                 PRIMARY KEY (session_id, key)
             );",
        ),
        // M11 — forks. A fork copies a session's transcript up to a point
        // into a new session and records where it came from, so a rewind
        // ("go back to before that message") never rewrites history: the
        // original stays complete and the fork carries on from the cut.
        M::up(
            "ALTER TABLE sessions ADD COLUMN forked_from TEXT;
             ALTER TABLE sessions ADD COLUMN forked_at_seq INTEGER;",
        ),
        // M12 — synthetic user rows. The transcript carries user-role
        // messages nobody typed (a background task's delivered output, a
        // fleet's aside, the image stub that follows a screenshot tool
        // result). They must reach the model, but they are not turns a
        // rewind can go back to, so they are flagged at write time instead
        // of guessed at from their content.
        M::up("ALTER TABLE messages ADD COLUMN synthetic INTEGER NOT NULL DEFAULT 0;"),
        // M13 — subagent lanes persist under the session that spawned them.
        // A lane is a session whose `parent_session` names its spawner: it
        // keeps a full transcript (so a finished lane can be inspected and
        // resumed), but it is not a chat — every listing of chats leaves lanes
        // out, and deleting the parent removes its lanes with it.
        M::up(
            "ALTER TABLE sessions ADD COLUMN parent_session TEXT NOT NULL DEFAULT '';
             CREATE INDEX IF NOT EXISTS idx_sessions_parent
                 ON sessions(parent_session) WHERE parent_session != '';",
        ),
        // M14 — reviewed notes are private to a workspace, outside exported messages.
        M::up(
            "CREATE TABLE project_memories (
            workspace TEXT NOT NULL,
            origin TEXT NOT NULL,
            seen TEXT NOT NULL,
            revision TEXT,
            source TEXT,
            title TEXT,
            body TEXT,
            PRIMARY KEY (workspace, origin)
        );",
        ),
        // M15 — local memories are independent of external version approvals.
        M::up(
            "CREATE TABLE native_memories (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            owner TEXT NOT NULL, slot TEXT NOT NULL, revision TEXT NOT NULL UNIQUE,
            body TEXT NOT NULL, previous TEXT, undo_for TEXT, UNIQUE(owner,slot)
        );",
        ),
        // M16 — a usage row that explains itself. `cost_nanos` and the three
        // rates freeze what the call cost when it was made, so a later rate
        // change can't re-price history; NULL means no rate was on hand at
        // write time, and readers price those rows from the current catalog
        // (M5's rule: an unavailable lookup is never recorded as a real $0).
        // `lineup` (now `combo`) and `stage` say which part of a multi-model run spent the
        // tokens, `requested_model` what was asked for before any fallback,
        // `turn_seq` the user message that started the turn, and
        // `request_id` joins the row to its line in `requests.jsonl`.
        M::up(
            "ALTER TABLE usage_events ADD COLUMN lineup TEXT NOT NULL DEFAULT '';
             ALTER TABLE usage_events ADD COLUMN stage TEXT NOT NULL DEFAULT '';
             ALTER TABLE usage_events ADD COLUMN requested_model TEXT NOT NULL DEFAULT '';
             ALTER TABLE usage_events ADD COLUMN request_id TEXT NOT NULL DEFAULT '';
             ALTER TABLE usage_events ADD COLUMN turn_seq INTEGER;
             ALTER TABLE usage_events ADD COLUMN cost_nanos INTEGER;
             ALTER TABLE usage_events ADD COLUMN input_rate REAL;
             ALTER TABLE usage_events ADD COLUMN cached_rate REAL;
             ALTER TABLE usage_events ADD COLUMN output_rate REAL;",
        ),
        // M17 — "lineups" became "model combos" before either was released.
        // Chats and usage recorded by builds from in between keep their combo.
        M::up(
            "ALTER TABLE usage_events RENAME COLUMN lineup TO combo;
             UPDATE session_state
                SET key = 'combo',
                    raw_json = json_set(json_remove(raw_json, '$.lineup'),
                                        '$.combo', json_extract(raw_json, '$.lineup'))
              WHERE key = 'lineup' AND json_valid(raw_json);",
        ),
    ])
}

/// `session_state` key for a subagent lane's record — the typed result its
/// parent read (label, status, summary, spend), written when the lane ends.
/// Shape is `harness_agent`'s `SubagentResult`; the store only relays it.
pub const LANE_STATE: &str = "lane";

/// `session_state` key for a chat's combo: which named set of stage models
/// it runs and the stage it is in. Shape is `harness_runtime`'s `ChatCombo`;
/// the store only relays it.
pub const COMBO_STATE: &str = "combo";

/// `session_state` key for a chat held in plan mode (`true`), so the
/// read-only latch survives the chat's agent being rebuilt.
pub const PLAN_MODE_STATE: &str = "plan_mode";

/// `session_state` key for a session's `map_agents` memo: finished rows by
/// (item, task, schema) hash, so a run re-issued after a restart only runs
/// what's left. Shape is a map of hash → `SubagentResult`.
pub const MAP_MEMO_STATE: &str = "map_memo";

/// How many characters of the first user message a session title keeps.
/// Titles label sidebar rows, overview rows, and pickers — one line each — so
/// the store clips in SQL rather than shipping a pasted document per session
/// on every list refresh.
pub const TITLE_CHARS: usize = 200;

/// How many characters a one-line message preview keeps (an overview's last
/// reply, a rewind picker's turn text). Slightly longer than a title: a reply
/// preview reads as a sentence or two.
pub const PREVIEW_CHARS: usize = 280;

/// How many imported conversations are persisted per transaction by
/// [`HistoryStore::import_conversations_iter`]. Small enough that a batch of
/// tool-heavy transcripts is a modest allocation; large enough that a history
/// of thousands does not pay per-conversation commit cost.
pub const IMPORT_BATCH: usize = 50;

/// `session_state` key marking a thread the user finished (written by the
/// host's finish command; shape is `{"settled_at": <unix secs>}` — the key and
/// field names predate the "finished" wording and are kept so existing marks
/// keep working). Key names live here — next to the overview query that joins
/// on them — so the writer and the reader can never drift apart.
pub const FINISHED_STATE: &str = "settle";

/// `session_state` key: unix seconds the user last *looked at* this thread —
/// opened its chat, or watched its turn finish. Written by the host's seen
/// mark; shape is a bare JSON integer. "Finished while you were away" is read
/// against it, per thread, so a loose end stays flagged until the user
/// actually opens it.
pub const SEEN_STATE: &str = "seen";

/// `session_state` key for a name the user gave the chat (a JSON string).
/// Absent, a chat is titled by its first user message; present, this wins
/// everywhere a title is read ([`HistoryStore::list_sessions`],
/// [`HistoryStore::thread_rows`]). Written by [`HistoryStore::rename_session`].
pub const TITLE_STATE: &str = "title";

/// `session_state` key for the provider service tier a chat runs its model on
/// (a JSON string, e.g. `"ultrafast"`). Absent means the default tier. It
/// belongs to the model it was picked for, so the host clears it whenever the
/// chat moves to another model.
pub const SERVICE_TIER_STATE: &str = "service_tier";

/// The user's name for a chat from its raw [`TITLE_STATE`] payload, or `None`
/// when there is none worth showing (absent, malformed, or blank).
fn custom_title(raw: Option<String>) -> Option<String> {
    raw.and_then(|raw| serde_json::from_str::<String>(&raw).ok())
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
}

/// `session_state` key for the agent's stream-rule repeat counters (which
/// once-per-session reminders have already fired).
pub const RULE_HISTORY_STATE: &str = "rule_history";

/// The `session_state` keys that are projections of the transcript — derived
/// from what the messages say, not facts about the session. A fork that cuts
/// the transcript leaves them out (they describe the source *now*, not as of
/// the cut); a plain copy carries them over unchanged.
const TRANSCRIPT_PROJECTION_KEYS: [&str; 1] = [RULE_HISTORY_STATE];

/// Bring `conn` up to the current schema.
///
/// `to_latest` reads the version before it takes the write lock, so when two
/// front ends upgrade at once the slower one replays steps that are already
/// done and fails. That attempt rolled back whole, and a second one sees the
/// version the winner committed. A real failure repeats and is returned.
fn migrate(conn: &mut Connection) -> Result<(), HistoryError> {
    use rusqlite_migration::{Error, MigrationDefinitionError::DatabaseTooFarAhead};

    let migrations = migrations();
    migrations
        .to_latest(conn)
        .or_else(|first| match first {
            Error::MigrationDefinition(DatabaseTooFarAhead) => Err(first),
            _ => migrations.to_latest(conn),
        })
        .map_err(|error| match error {
            Error::MigrationDefinition(DatabaseTooFarAhead) => HistoryError::NewerSchema,
            error => HistoryError::Migration(error),
        })
}

/// Errors from the history store.
#[derive(Debug, thiserror::Error)]
pub enum HistoryError {
    #[error("history store is unavailable after a failed operation; restart the application to reopen the database")]
    Poisoned,
    #[error("could not inspect history filesystem at {path}: {source}")]
    FilesystemProbe {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("could not decode exported history as UTF-8: {0}")]
    ExportEncoding(#[from] std::string::FromUtf8Error),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("schema migration failed: {0}")]
    Migration(#[source] rusqlite_migration::Error),
    #[error("this chat history was last opened by a newer version of oxen-harness. Update both the CLI and the desktop app to the latest version, then try again; your chats are safe")]
    NewerSchema,
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("Memories changed since this review. Refresh and review the selection again.")]
    StaleMemory,
    #[error("A memory copy must contain text and fit within 2 MiB.")]
    InvalidMemory,
    #[error("Use 1–4096 bytes of plain text without credentials for a native memory.")]
    UnsafeMemory,
    #[error("session not found: {0}")]
    SessionNotFound(String),
    /// Writing an export to its destination failed (the store itself is fine).
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Metadata describing a session (one working-directory-scoped run).
///
/// Beyond `workspace` + `model`, sessions record enough of the runtime they were
/// created under that resuming an old one isn't ambiguous as providers, local
/// models, tools, and themes evolve. Unknown fields default to empty/`None`, so
/// callers can fill only what they have (`..Default::default()`).
#[derive(Debug, Clone, Default)]
pub struct SessionMeta {
    pub workspace: String,
    pub model: String,
    /// The inference provider (currently always `"oxen"`).
    pub provider: String,
    /// The resolved base URL the session ran against (captures local vs cloud).
    pub base_url: String,
    /// `"local"` or `"cloud"` when known, else empty.
    pub mode: String,
    /// The model's context window in tokens, if a non-default one was set.
    pub context_window: Option<i64>,
    /// An identifier for the system-prompt revision the session was seeded with.
    pub system_prompt_version: String,
    /// The active theme slug at creation time.
    pub theme: String,
    /// The session that spawned this one, for a subagent lane; empty for a
    /// chat. Lanes are left out of every chat listing and are deleted with
    /// their parent (see [`HistoryStore::lanes_of`]).
    pub parent_session: String,
}

/// [`SessionMeta::mode`] for a session on a local `llama-server`.
pub const MODE_LOCAL: &str = "local";
/// [`SessionMeta::mode`] for a session on the configured cloud endpoint.
pub const MODE_CLOUD: &str = "cloud";

/// The model a session runs on and how it is reached — the part of
/// [`SessionMeta`] a mid-chat model switch rewrites.
#[derive(Debug, Clone, Copy)]
pub struct SessionEndpoint<'a> {
    pub model: &'a str,
    pub base_url: &'a str,
    /// [`MODE_LOCAL`] or [`MODE_CLOUD`].
    pub mode: &'a str,
    pub context_window: Option<i64>,
}

/// A session as shown in the chat-history list: its metadata plus a derived
/// title (the first user message) and how many messages it holds.
#[derive(Debug, Clone, Serialize)]
pub struct SessionSummary {
    pub id: String,
    pub workspace: String,
    pub model: String,
    pub created_at: i64,
    /// The first user message's text, used as the conversation title. Clipped
    /// to [`TITLE_CHARS`] characters in SQL: a pasted stack trace or file body
    /// as the opening prompt would otherwise ride along in every list refresh.
    pub title: Option<String>,
    pub message_count: i64,
    /// Training-data review status: `""` (unreviewed), `"kept"`, or `"rejected"`.
    pub review_status: String,
    /// Where the conversation came from: `""` for native chats, else the
    /// import source (`"claude-code"`, `"cursor"`).
    pub source: String,
}

/// One session as an overview surface reads it: summary metadata plus the
/// freshness facts and marks that decide whether it needs the user.
#[derive(Debug, Clone)]
pub struct ThreadRow {
    pub id: String,
    pub workspace: String,
    pub model: String,
    pub created_at: i64,
    /// The first user message's text (the conversation title), clipped to
    /// [`TITLE_CHARS`] characters like [`SessionSummary::title`].
    pub title: String,
    pub message_count: i64,
    /// The newest message's timestamp, falling back to session creation.
    pub last_activity_at: i64,
    /// The last message's role — `"user"`/`"tool"` means the transcript stops
    /// mid-turn (a reply never arrived), the cheapest honest "left dangling"
    /// signal we have.
    pub last_role: String,
    /// The opening of the newest assistant message (clipped in SQL) — the
    /// thread's "last word". Empty when the model never replied.
    pub last_reply: String,
    /// Unix seconds under [`FINISHED_STATE`]; `0` while the thread is open.
    pub finished_at: i64,
    /// Unix seconds under [`SEEN_STATE`]; `0` when the thread was never
    /// opened since the mark existed.
    pub seen_at: i64,
    /// Training-data curation status: `""` (unreviewed), `"kept"`, `"rejected"`.
    pub review_status: String,
}

/// Accumulated usage for a single model, summed across every session and
/// project — the source data for per-model token and dollar summaries.
#[derive(Debug, Clone, Serialize)]
pub struct ModelUsage {
    pub model: String,
    /// `oxen_cloud` for hub.oxen.ai (catalog-priced), otherwise `unpriced`
    /// for local or custom endpoints whose billing cannot be inferred.
    pub source: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    /// The part of `prompt_tokens` the provider served from its prompt
    /// cache, which bills at the model's cached-input rate when it has one.
    pub cached_prompt_tokens: i64,
    /// The part of `prompt_tokens` written into the provider's prompt cache,
    /// which bills at a premium over the input rate.
    pub cache_write_tokens: i64,
    /// How many model calls these tokens are summed over.
    pub calls: i64,
    /// What these calls cost in nano-dollars, frozen when they were made.
    /// `None` for calls recorded with no rate on hand: price those from the
    /// current catalog (see [`crate::spend`]). Aggregates never mix the two,
    /// so a model can appear as one frozen row and one unfrozen row.
    pub cost_nanos: Option<i64>,
}

/// Per-call attribution recorded alongside one usage event. Everything is
/// optional-by-default so callers that only know token counts (or older
/// paths) record empty/zero detail rather than fabricating values.
#[derive(Debug, Clone, Copy, Default)]
pub struct UsageDetail<'a> {
    /// The session that spent these tokens: a fleet lane's own id (roll a
    /// tree up with `HistoryStore::usage_for_tree`), or for a detached side
    /// agent the session that spawned it. Empty only when nothing claims
    /// the spend.
    pub session_id: &'a str,
    /// What kind of call this was: `"turn"` (a turn-loop round), `"summary"`
    /// (compaction), `"oneshot"` (side completions), or empty when unknown.
    pub kind: &'a str,
    /// Prompt tokens the provider served from its prompt cache.
    pub cached_prompt_tokens: usize,
    /// Prompt tokens the provider wrote into its cache (billed at a premium).
    pub cache_write_tokens: usize,
    /// Wall-clock request latency, when measured.
    pub latency_ms: Option<u64>,
    /// Transient-failure retries burned before this call landed.
    pub retries: u32,
    /// The combo the session was running, or empty for a single-model chat.
    pub combo: &'a str,
    /// The combo stage that made the call (`"plan"`, `"implement"`, …), or
    /// empty outside a combo.
    pub stage: &'a str,
    /// The model the call asked for. Differs from the row's model when a
    /// fallback answered; empty when unknown.
    pub requested_model: &'a str,
    /// The id this call carries in the developer request log.
    pub request_id: &'a str,
    /// The `seq` of the user message that started the turn, when the call
    /// belongs to one.
    pub turn_seq: Option<i64>,
    /// The rates in force for the row's model when the call was made. With
    /// them the row's cost is frozen; without, it is priced when read.
    pub rate: Option<harness_core::pricing::ModelPricing>,
}

/// One session's token spend (see `HistoryStore::usage_for_session`),
/// including whatever its detached lanes and review steps burned.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct SessionUsage {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
}

/// One session of a chat's tree (see `HistoryStore::session_tree`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeMember {
    pub id: String,
    pub workspace: String,
}

/// One subagent lane of a session (see `HistoryStore::lanes_of`): its own
/// session id and, once it has finished, the record its parent read.
#[derive(Debug, Clone, Serialize)]
pub struct LaneSummary {
    pub id: String,
    pub created_at: i64,
    /// The persisted [`LANE_STATE`] record, as written by the agent crate.
    pub record: Option<serde_json::Value>,
}

/// Ledger-wide cache economics (see `HistoryStore::cache_usage_totals`).
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct CacheUsageTotals {
    pub prompt_tokens: i64,
    pub cached_prompt_tokens: i64,
    pub cache_write_tokens: i64,
}

/// Token throughput for one local-calendar day, used by the yearly activity
/// grid. `date` is `YYYY-MM-DD` in the machine's local timezone.
#[derive(Debug, Clone, Serialize)]
pub struct DailyUsage {
    pub date: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
}

/// A SQLite store of sessions and their verbatim message transcripts.
///
/// The connection is wrapped in a `Mutex` so the store is `Send + Sync` and can
/// be shared across threads (e.g. via `Arc`) by the agent loop and, later, the
/// Tauri app.
pub struct HistoryStore {
    conn: Mutex<Connection>,
    /// Usage rows this process failed to write (see
    /// [`HistoryStore::usage_write_failures`]).
    pub(crate) usage_write_failures: std::sync::atomic::AtomicU64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChildSession {
    pub id: String,
    pub messages: usize,
    pub first_prompt: Option<serde_json::Value>,
    pub last_message: Option<serde_json::Value>,
    /// The persisted [`LANE_STATE`] record, once it has finished.
    pub record: Option<serde_json::Value>,
}

/// One stored message, for showing a conversation rather than resuming it.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredMessage {
    pub seq: i64,
    /// Unix seconds.
    pub created_at: i64,
    /// Written by the harness in the user's role.
    pub synthetic: bool,
    pub message: serde_json::Value,
}

impl HistoryStore {
    /// Open (creating if needed) a store at `path`, running migrations.
    ///
    /// On a local filesystem the connection uses WAL journaling, so a reader
    /// (another front end, an exporter) never blocks the agent's writes. On a
    /// network mount (NFS/SMB) it keeps SQLite's default rollback journal —
    /// WAL's memory-mapped `-shm` file and POSIX locks are unreliable there
    /// and can SIGBUS the process when the server drops a mapped page.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, HistoryError> {
        let path = path.as_ref();
        let conn = Connection::open(path)?;
        // Wait out a concurrent writer instead of failing fast with SQLITE_BUSY
        // (two front ends sharing one history database is a supported setup).
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        if !crate::netfs::is_network_filesystem(path).map_err(|source| {
            HistoryError::FilesystemProbe {
                path: path.to_path_buf(),
                source,
            }
        })? {
            // Best-effort: `journal_mode` returns the mode actually in effect;
            // a refusal (e.g. an exotic filesystem) just keeps the default.
            let _ = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get::<_, String>(0));
        }
        Self::from_connection(conn)
    }

    /// Open an in-memory store (used for tests).
    pub fn open_in_memory() -> Result<Self, HistoryError> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn)
    }

    fn from_connection(mut conn: Connection) -> Result<Self, HistoryError> {
        // `foreign_keys` is a per-connection pragma and a no-op inside a
        // transaction, so set it before running migrations (which open their
        // own transaction).
        conn.pragma_update(None, "foreign_keys", true)?;
        migrate(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            usage_write_failures: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// Create a new session, returning its generated id.
    pub fn create_session(&self, meta: &SessionMeta) -> Result<String, HistoryError> {
        let id = uuid::Uuid::new_v4().to_string();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO sessions
                 (id, workspace, model, provider, base_url, mode,
                  context_window, system_prompt_version, theme, created_at,
                  parent_session)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            rusqlite::params![
                id,
                meta.workspace,
                meta.model,
                meta.provider,
                meta.base_url,
                meta.mode,
                meta.context_window,
                meta.system_prompt_version,
                meta.theme,
                now(),
                meta.parent_session
            ],
        )?;
        Ok(id)
    }

    /// Copy `source` into a new session, keeping every message with
    /// `seq <= through_seq` (all of them when `None`) with their sequence
    /// numbers, plus the context snapshot when it predates the cut. Session
    /// state comes along too, except that a cut fork leaves out the keys that
    /// are projections of the transcript ([`RULE_HISTORY_STATE`]): those rows
    /// describe the source *now*, not as of the cut. Returns the new
    /// session's id. The source is untouched — a fork is how
    /// a rewind keeps history complete.
    pub fn fork_session(
        &self,
        source: &str,
        through_seq: Option<i64>,
    ) -> Result<String, HistoryError> {
        let id = uuid::Uuid::new_v4().to_string();
        let cut = through_seq.unwrap_or(i64::MAX);
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let copied = tx.execute(
            "INSERT INTO sessions
                 (id, workspace, model, provider, base_url, mode, context_window,
                  system_prompt_version, theme, created_at, review_status, source,
                  source_ref, forked_from, forked_at_seq)
             SELECT ?1, workspace, model, provider, base_url, mode, context_window,
                    system_prompt_version, theme, ?2, '', '', '', id, ?3
             FROM sessions WHERE id = ?4",
            rusqlite::params![id, now(), through_seq, source],
        )?;
        if copied == 0 {
            return Err(HistoryError::SessionNotFound(source.to_string()));
        }
        tx.execute(
            "INSERT INTO messages
                 (session_id, seq, role, content, raw_json, created_at, synthetic)
             SELECT ?1, seq, role, content, raw_json, created_at, synthetic
             FROM messages WHERE session_id = ?2 AND seq <= ?3 ORDER BY seq",
            rusqlite::params![id, source, cut],
        )?;
        tx.execute(
            "INSERT INTO context_snapshots (session_id, through_seq, raw_json)
             SELECT ?1, through_seq, raw_json FROM context_snapshots
             WHERE session_id = ?2 AND through_seq <= ?3",
            rusqlite::params![id, source, cut],
        )?;
        if through_seq.is_some() {
            tx.execute(
                "INSERT INTO session_state (session_id, key, raw_json)
                 SELECT ?1, key, raw_json FROM session_state
                 WHERE session_id = ?2 AND key NOT IN (?3)",
                rusqlite::params![id, source, TRANSCRIPT_PROJECTION_KEYS[0]],
            )?;
        } else {
            tx.execute(
                "INSERT INTO session_state (session_id, key, raw_json)
                 SELECT ?1, key, raw_json FROM session_state WHERE session_id = ?2",
                rusqlite::params![id, source],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }

    /// The session a fork was cut from, and the last sequence number it
    /// kept, when this session is a fork.
    pub fn forked_from(
        &self,
        session_id: &str,
    ) -> Result<Option<(String, Option<i64>)>, HistoryError> {
        use rusqlite::OptionalExtension;
        let conn = self.lock()?;
        let row = conn
            .query_row(
                "SELECT forked_from, forked_at_seq FROM sessions WHERE id = ?1",
                [session_id],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                    ))
                },
            )
            .optional()?;
        Ok(row.and_then(|(from, seq)| from.map(|f| (f, seq))))
    }

    /// Every message the user actually sent, as `(seq, preview)`, oldest
    /// first — the points a rewind can go back to. Synthetic user-role rows
    /// (delivered task output, fleet asides, tool-image stubs) are left out.
    /// The preview is clipped to [`PREVIEW_CHARS`] characters: every consumer
    /// shows one line per turn, and a pasted document should not be loaded
    /// whole just to pick it from a list.
    pub fn user_turns(&self, session_id: &str) -> Result<Vec<(i64, String)>, HistoryError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT seq, COALESCE(substr(content, 1, {PREVIEW_CHARS}), '') FROM messages
             WHERE session_id = ?1 AND role = 'user' AND synthetic = 0 ORDER BY seq",
        ))?;
        let rows = stmt.query_map([session_id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Where to cut a rewind to just before the message at `turn_seq`: the
    /// highest `seq` that leaves the fork ending on a complete exchange.
    /// Usually that is simply `turn_seq - 1`, but a user message can follow a
    /// tool round directly (an interjection lands between the results and
    /// the model's next reply; a turn may have been interrupted), and a fork
    /// that ends on tool results or an unanswered tool call would start its
    /// next model call mid-round. The cut walks back over such rows to the
    /// last plain assistant reply, user message, or system prompt; `-1`
    /// means nothing survives (the fork starts empty).
    pub fn rewind_cut(&self, session_id: &str, turn_seq: i64) -> Result<i64, HistoryError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT seq, role, raw_json FROM messages
             WHERE session_id = ?1 AND seq < ?2 ORDER BY seq DESC",
        )?;
        let rows = stmt.query_map(rusqlite::params![session_id, turn_seq], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (seq, role, raw_json) = row?;
            let mid_round = match role.as_str() {
                "tool" => true,
                "assistant" => serde_json::from_str::<serde_json::Value>(&raw_json)
                    .ok()
                    .and_then(|v| {
                        v.get("tool_calls")
                            .and_then(|c| c.as_array())
                            .map(|c| !c.is_empty())
                    })
                    .unwrap_or(false),
                _ => false,
            };
            if !mid_round {
                return Ok(seq);
            }
        }
        Ok(-1)
    }

    pub(crate) fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, HistoryError> {
        self.conn.lock().map_err(|_| HistoryError::Poisoned)
    }

    /// Read an app-wide counter (`app_meta`), or `None` if it was never set.
    pub fn meta_get_i64(&self, key: &str) -> Result<Option<i64>, HistoryError> {
        use rusqlite::OptionalExtension;
        let conn = self.lock()?;
        let value = conn
            .query_row("SELECT value FROM app_meta WHERE key = ?1", [key], |row| {
                row.get::<_, i64>(0)
            })
            .optional()?;
        Ok(value)
    }

    /// Set an app-wide counter (`app_meta`) to an absolute value.
    pub fn meta_set_i64(&self, key: &str, value: i64) -> Result<(), HistoryError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO app_meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![key, value],
        )?;
        Ok(())
    }

    /// Atomically add `delta` to an app-wide counter (`app_meta`), creating it at
    /// `delta` if absent, and return the new total. Keeps running aggregates cheap
    /// to update without read-modify-write races across sessions.
    pub fn meta_add_i64(&self, key: &str, delta: i64) -> Result<i64, HistoryError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO app_meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = value + excluded.value",
            rusqlite::params![key, delta],
        )?;
        let value = conn.query_row("SELECT value FROM app_meta WHERE key = ?1", [key], |row| {
            row.get::<_, i64>(0)
        })?;
        Ok(value)
    }

    /// External clients may reopen native root chats, including empty ones, but never
    /// imported transcripts or detached subagents.
    pub fn resumable_workspace(&self, id: &str) -> Result<std::path::PathBuf, HistoryError> {
        let workspace: String = self
            .lock()?
            .query_row(
                "SELECT workspace FROM sessions WHERE id=?1 AND source='' AND parent_session=''",
                [id],
                |row| row.get(0),
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => {
                    HistoryError::SessionNotFound(id.to_owned())
                }
                other => HistoryError::Sqlite(other),
            })?;
        Ok(workspace.into())
    }

    /// Look up a session's metadata, erroring if it does not exist.
    ///
    /// Used to resume a previous session (restoring its workspace + model).
    pub fn session_meta(&self, session_id: &str) -> Result<SessionMeta, HistoryError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT workspace, model, provider, base_url, mode,
                    context_window, system_prompt_version, theme, parent_session
             FROM sessions WHERE id = ?1",
            [session_id],
            |row| {
                Ok(SessionMeta {
                    workspace: row.get(0)?,
                    model: row.get(1)?,
                    provider: row.get(2)?,
                    base_url: row.get(3)?,
                    mode: row.get(4)?,
                    context_window: row.get(5)?,
                    system_prompt_version: row.get(6)?,
                    theme: row.get(7)?,
                    parent_session: row.get(8)?,
                })
            },
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => {
                HistoryError::SessionNotFound(session_id.to_string())
            }
            other => HistoryError::Sqlite(other),
        })
    }

    /// Record where a session now runs — a mid-chat model switch. The row is
    /// what a cold resume rebuilds the chat from, so without this a reopened
    /// chat would come back on whatever model another chat picked last.
    pub fn set_session_model(
        &self,
        session_id: &str,
        endpoint: &SessionEndpoint<'_>,
    ) -> Result<(), HistoryError> {
        let conn = self.lock()?;
        let updated = conn.execute(
            "UPDATE sessions
             SET model = ?2, base_url = ?3, mode = ?4, context_window = ?5
             WHERE id = ?1",
            rusqlite::params![
                session_id,
                endpoint.model,
                endpoint.base_url,
                endpoint.mode,
                endpoint.context_window
            ],
        )?;
        if updated == 0 {
            return Err(HistoryError::SessionNotFound(session_id.to_string()));
        }
        Ok(())
    }

    /// List sessions that hold at least one user message, newest first.
    ///
    /// Each summary carries the first user message as a title so the UI can show
    /// a readable label — unless the user named the chat, in which case that
    /// name wins ([`TITLE_STATE`]). Brand-new sessions that only contain the
    /// seeded system prompt are omitted — they have no user turn to title them
    /// with. The title is clipped in SQL ([`TITLE_CHARS`]) so the whole history
    /// list stays small no matter how much was pasted into an opening prompt.
    pub fn list_sessions(&self) -> Result<Vec<SessionSummary>, HistoryError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT s.id, s.workspace, s.model, s.created_at,
                    (SELECT substr(m.content, 1, {TITLE_CHARS}) FROM messages m
                       WHERE m.session_id = s.id AND m.role = 'user'
                         AND m.content IS NOT NULL
                       ORDER BY m.seq ASC LIMIT 1) AS title,
                    (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id) AS msg_count,
                    s.review_status, s.source,
                    (SELECT raw_json FROM session_state t
                       WHERE t.session_id = s.id AND t.key = ?1) AS custom_title
             FROM sessions s
             WHERE s.parent_session = ''
             ORDER BY s.created_at DESC",
        ))?;
        let rows = stmt.query_map([TITLE_STATE], |row| {
            Ok((
                row.get::<_, Option<String>>(8)?,
                SessionSummary {
                    id: row.get(0)?,
                    workspace: row.get(1)?,
                    model: row.get(2)?,
                    created_at: row.get(3)?,
                    title: row.get(4)?,
                    message_count: row.get(5)?,
                    review_status: row.get(6)?,
                    source: row.get(7)?,
                },
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (custom, mut summary) = row?;
            // Skip sessions with no user turn (e.g. opened but never used).
            if summary.title.is_some() {
                if let Some(name) = custom_title(custom) {
                    summary.title = Some(name);
                }
                out.push(summary);
            }
        }
        Ok(out)
    }

    /// Give a session a name of the user's choosing, shown in place of its
    /// first-message title everywhere. Whitespace-only clears the name, so the
    /// chat goes back to titling itself. Clipped to [`TITLE_CHARS`] like the
    /// titles it replaces.
    pub fn rename_session(&self, session_id: &str, title: &str) -> Result<(), HistoryError> {
        let name: String = title.trim().chars().take(TITLE_CHARS).collect();
        if name.is_empty() {
            self.clear_session_state(session_id, TITLE_STATE)
        } else {
            self.save_session_state(session_id, TITLE_STATE, &name)
        }
    }

    /// Everything an overview needs about every native session, in one query.
    ///
    /// Ordered newest-activity first. Sessions without a user turn are skipped
    /// (same rule as [`Self::list_sessions`] — nothing to title them with), as
    /// are imported transcripts: another tool's history is reading material,
    /// not a thread of ours to finish.
    pub fn thread_rows(&self) -> Result<Vec<ThreadRow>, HistoryError> {
        let conn = self.lock()?;
        // One grouped pass over messages finds each session's landmarks (the
        // seqs of its title / last / last-reply messages, its count, its last
        // activity); the landmark rows are then fetched by (session_id, seq)
        // point-joins on the unique index. Overviews poll this on every
        // refresh — five correlated per-session scans added up. Title and
        // reply are clipped in SQL: a row only ever shows a line of each.
        let mut stmt = conn.prepare(&format!(
            "SELECT s.id, s.workspace, s.model, s.created_at,
                    substr(title.content, 1, {TITLE_CHARS}) AS title,
                    COALESCE(agg.msg_count, 0),
                    COALESCE(agg.last_msg_at, s.created_at) AS last_activity,
                    COALESCE(last.role, ''),
                    COALESCE(substr(reply.content, 1, {PREVIEW_CHARS}), ''),
                    COALESCE(json_extract(finished.raw_json, '$.settled_at'), 0),
                    s.review_status,
                    COALESCE(CAST(seen.raw_json AS INTEGER), 0),
                    named.raw_json
             FROM sessions s
             LEFT JOIN (SELECT session_id,
                               COUNT(*) AS msg_count,
                               MAX(created_at) AS last_msg_at,
                               MAX(seq) AS last_seq,
                               MIN(CASE WHEN role = 'user' AND content IS NOT NULL
                                        THEN seq END) AS title_seq,
                               MAX(CASE WHEN role = 'assistant' AND content IS NOT NULL
                                             AND content != ''
                                        THEN seq END) AS reply_seq
                        FROM messages
                        WHERE session_id IN (SELECT id FROM sessions
                                             WHERE source = '' AND parent_session = '')
                        GROUP BY session_id) agg
                    ON agg.session_id = s.id
             LEFT JOIN messages title
                    ON title.session_id = s.id AND title.seq = agg.title_seq
             LEFT JOIN messages last
                    ON last.session_id = s.id AND last.seq = agg.last_seq
             LEFT JOIN messages reply
                    ON reply.session_id = s.id AND reply.seq = agg.reply_seq
             LEFT JOIN session_state finished
                    ON finished.session_id = s.id AND finished.key = ?1
             LEFT JOIN session_state seen
                    ON seen.session_id = s.id AND seen.key = ?2
             LEFT JOIN session_state named
                    ON named.session_id = s.id AND named.key = ?3
             WHERE s.source = '' AND s.parent_session = ''
             ORDER BY last_activity DESC",
        ))?;
        let params = [FINISHED_STATE, SEEN_STATE, TITLE_STATE];
        let rows = stmt.query_map(params, |row| {
            Ok((
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(12)?,
                ThreadRow {
                    id: row.get(0)?,
                    workspace: row.get(1)?,
                    model: row.get(2)?,
                    created_at: row.get(3)?,
                    title: String::new(),
                    message_count: row.get(5)?,
                    last_activity_at: row.get(6)?,
                    last_role: row.get(7)?,
                    last_reply: row.get(8)?,
                    finished_at: row.get(9)?,
                    review_status: row.get(10)?,
                    seen_at: row.get(11)?,
                },
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (title, custom, mut thread_row) = row?;
            if let Some(title) = title {
                thread_row.title = custom_title(custom).unwrap_or(title);
                out.push(thread_row);
            }
        }
        Ok(out)
    }

    /// When each workspace was last used: the newest message timestamp across
    /// its sessions, falling back to session creation for message-less chats.
    /// Native chats only — imported transcripts keep their source tool's cwd
    /// as workspace and must not move project ordering.
    pub fn workspace_last_used(
        &self,
    ) -> Result<std::collections::HashMap<String, i64>, HistoryError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT s.workspace,
                    MAX(COALESCE((SELECT MAX(m.created_at) FROM messages m
                                    WHERE m.session_id = s.id),
                                 s.created_at))
             FROM sessions s
             WHERE s.source = '' AND s.parent_session = ''
             GROUP BY s.workspace",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let mut out = std::collections::HashMap::new();
        for row in rows {
            let (workspace, last_used): (String, i64) = row?;
            out.insert(workspace, last_used);
        }
        Ok(out)
    }

    /// How many native chats each workspace holds — the project list's chat
    /// counts. Counted in SQL rather than by materializing `list_sessions`:
    /// that builds a titled summary per session just to be tallied and
    /// dropped. Same population as [`Self::list_sessions`] filtered to
    /// `source == ""` — sessions with no user turn yet are left out, so a
    /// directory whose only chat is an unused blank one does not count as
    /// having history. Imported transcripts keep their source tool's cwd as
    /// workspace and would otherwise mint phantom projects.
    pub fn session_counts_by_workspace(
        &self,
    ) -> Result<std::collections::HashMap<String, usize>, HistoryError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT s.workspace, COUNT(*)
             FROM sessions s
             WHERE s.source = '' AND s.parent_session = ''
               AND EXISTS (SELECT 1 FROM messages m
                            WHERE m.session_id = s.id AND m.role = 'user'
                              AND m.content IS NOT NULL)
             GROUP BY s.workspace",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let mut out = std::collections::HashMap::new();
        for row in rows {
            let (workspace, count): (String, i64) = row?;
            out.insert(workspace, count.max(0) as usize);
        }
        Ok(out)
    }

    /// Append a message to a session, stored verbatim.
    ///
    /// `message` is serialized in full to the `raw_json` column. The `role` and
    /// any top-level `content` string are also extracted for convenient queries.
    /// The per-session `seq` is assigned automatically.
    pub fn append_message<T: Serialize>(
        &self,
        session_id: &str,
        message: &T,
    ) -> Result<i64, HistoryError> {
        let value = serde_json::to_value(message)?;
        let role = value
            .get("role")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let content = crate::content::derive_content_text(value.get("content"));
        let raw_json = serde_json::to_string(&value)?;

        append_message_row(
            &*self.lock()?,
            session_id,
            &role,
            content.as_deref(),
            &raw_json,
            false,
        )
    }

    /// Append an already-serialized message without building an intermediate
    /// `serde_json::Value`. `content` is only the small queryable preview/title;
    /// `raw_json` remains the complete source of truth.
    pub fn append_raw_message(
        &self,
        session_id: &str,
        role: &str,
        content: Option<&str>,
        raw_json: &str,
    ) -> Result<i64, HistoryError> {
        append_message_row(&*self.lock()?, session_id, role, content, raw_json, false)
    }

    /// Like [`Self::append_raw_message`], for a message the harness composed
    /// rather than the user typed — a delivered background result, a fleet's
    /// aside, the image stub after a tool result. It is part of the transcript
    /// the model sees, but [`Self::user_turns`] never offers it as a rewind
    /// point.
    pub fn append_raw_synthetic_message(
        &self,
        session_id: &str,
        role: &str,
        content: Option<&str>,
        raw_json: &str,
    ) -> Result<i64, HistoryError> {
        append_message_row(&*self.lock()?, session_id, role, content, raw_json, true)
    }

    /// Return the verbatim message JSON values for a session, ordered by `seq`.
    pub fn messages(&self, session_id: &str) -> Result<Vec<serde_json::Value>, HistoryError> {
        let conn = self.lock()?;
        let mut stmt =
            conn.prepare("SELECT raw_json FROM messages WHERE session_id = ?1 ORDER BY seq ASC")?;
        let rows = stmt.query_map([session_id], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            let raw: String = row?;
            out.push(serde_json::from_str(&raw)?);
        }
        Ok(out)
    }

    /// Deserialize messages directly into their destination type, avoiding an
    /// intermediate JSON tree. Only rows after `after_seq` are returned.
    pub fn messages_typed_after<T: DeserializeOwned>(
        &self,
        session_id: &str,
        after_seq: i64,
    ) -> Result<Vec<T>, HistoryError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT raw_json FROM messages
             WHERE session_id = ?1 AND seq > ?2 ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map(rusqlite::params![session_id, after_seq], |row| {
            row.get::<_, String>(0)
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(serde_json::from_str(&row?)?);
        }
        Ok(out)
    }

    /// Pass -1 for every message.
    pub fn stored_messages_after(
        &self,
        session_id: &str,
        after_seq: i64,
    ) -> Result<Vec<StoredMessage>, HistoryError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT seq, created_at, synthetic, raw_json FROM messages
             WHERE session_id = ?1 AND seq > ?2 ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map(rusqlite::params![session_id, after_seq], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (seq, created_at, synthetic, raw) = row?;
            out.push(StoredMessage {
                seq,
                created_at,
                synthetic,
                message: serde_json::from_str(&raw)?,
            });
        }
        Ok(out)
    }

    /// Only the ones it started directly, oldest first.
    pub fn child_sessions(&self, session_id: &str) -> Result<Vec<ChildSession>, HistoryError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT s.id,
                    (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id),
                    (SELECT raw_json FROM messages m WHERE m.session_id = s.id
                      AND m.role = 'user' ORDER BY seq ASC LIMIT 1),
                    (SELECT raw_json FROM messages m WHERE m.session_id = s.id
                      ORDER BY seq DESC LIMIT 1),
                    (SELECT raw_json FROM session_state l WHERE l.session_id = s.id
                      AND l.key = ?2)
             FROM sessions s WHERE s.parent_session = ?1
             ORDER BY s.created_at ASC, s.id ASC",
        )?;
        let rows = stmt.query_map(rusqlite::params![session_id, LANE_STATE], |row| {
            let raw = |n| row.get::<_, Option<String>>(n);
            Ok((row.get(0)?, row.get(1)?, raw(2)?, raw(3)?, raw(4)?))
        })?;
        let parse = |raw: Option<String>| raw.map(|raw| serde_json::from_str(&raw)).transpose();
        let mut out = Vec::new();
        for row in rows {
            let (id, messages, first_prompt, last_message, record) = row?;
            out.push(ChildSession {
                id,
                messages,
                first_prompt: parse(first_prompt)?,
                last_message: parse(last_message)?,
                record: parse(record)?,
            });
        }
        Ok(out)
    }

    /// Save the agent's compact active context through a persisted message seq.
    pub fn save_context_snapshot<T: Serialize>(
        &self,
        session_id: &str,
        through_seq: i64,
        messages: &T,
    ) -> Result<(), HistoryError> {
        let raw = serde_json::to_string(messages)?;
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO context_snapshots (session_id, through_seq, raw_json)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(session_id) DO UPDATE SET
                 through_seq = excluded.through_seq,
                 raw_json = excluded.raw_json",
            rusqlite::params![session_id, through_seq, raw],
        )?;
        Ok(())
    }

    /// Load the latest compact active-context checkpoint, when one exists.
    pub fn context_snapshot<T: DeserializeOwned>(
        &self,
        session_id: &str,
    ) -> Result<Option<(i64, T)>, HistoryError> {
        use rusqlite::OptionalExtension;
        let conn = self.lock()?;
        let row = conn
            .query_row(
                "SELECT through_seq, raw_json FROM context_snapshots WHERE session_id = ?1",
                [session_id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        row.map(|(seq, raw)| Ok((seq, serde_json::from_str(&raw)?)))
            .transpose()
    }

    /// Save one compact, typed projection owned by an agent feature.
    ///
    /// This is intentionally separate from the verbatim transcript: state such
    /// as once-per-session rule history affects future behavior but is not a
    /// message the user or model said.
    pub fn save_session_state<T: Serialize>(
        &self,
        session_id: &str,
        key: &str,
        value: &T,
    ) -> Result<(), HistoryError> {
        let raw = serde_json::to_string(value)?;
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO session_state (session_id, key, raw_json)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(session_id, key) DO UPDATE SET raw_json = excluded.raw_json",
            rusqlite::params![session_id, key, raw],
        )?;
        Ok(())
    }

    /// Remove one per-session projection. Idempotent: clearing a key that was
    /// never saved is a no-op.
    pub fn clear_session_state(&self, session_id: &str, key: &str) -> Result<(), HistoryError> {
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM session_state WHERE session_id = ?1 AND key = ?2",
            rusqlite::params![session_id, key],
        )?;
        Ok(())
    }

    /// Load a typed per-session projection, or `None` when that feature has not
    /// saved state for this session yet.
    pub fn session_state<T: DeserializeOwned>(
        &self,
        session_id: &str,
        key: &str,
    ) -> Result<Option<T>, HistoryError> {
        use rusqlite::OptionalExtension;
        let conn = self.lock()?;
        let raw = conn
            .query_row(
                "SELECT raw_json FROM session_state
                 WHERE session_id = ?1 AND key = ?2",
                rusqlite::params![session_id, key],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        raw.map(|raw| serde_json::from_str(&raw).map_err(HistoryError::from))
            .transpose()
    }

    /// Permanently delete a session and its messages, along with every
    /// subagent lane it spawned. Idempotent: deleting a session that doesn't
    /// exist is a no-op. Messages are removed first to respect the foreign
    /// key, all in one transaction so it's all-or-nothing.
    pub fn delete_session(&self, session_id: &str) -> Result<(), HistoryError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM messages WHERE session_id = ?1
                OR session_id IN (SELECT id FROM sessions WHERE parent_session = ?1)",
            [session_id],
        )?;
        tx.execute(
            "DELETE FROM sessions WHERE id = ?1 OR parent_session = ?1",
            [session_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The subagent lanes `parent` spawned, oldest first, each with its
    /// persisted record ([`LANE_STATE`]) when the lane has finished. Lanes
    /// still running have no record yet — the host's live registry knows
    /// those.
    pub fn lanes_of(&self, parent: &str) -> Result<Vec<LaneSummary>, HistoryError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT s.id, s.created_at, lane.raw_json
             FROM sessions s
             LEFT JOIN session_state lane
                    ON lane.session_id = s.id AND lane.key = ?2
             WHERE s.parent_session = ?1
             ORDER BY s.created_at ASC, s.id ASC",
        )?;
        let rows = stmt.query_map(rusqlite::params![parent, LANE_STATE], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, created_at, raw) = row?;
            let record = raw.map(|raw| serde_json::from_str(&raw)).transpose()?;
            out.push(LaneSummary {
                id,
                created_at,
                record,
            });
        }
        Ok(out)
    }

    /// The final assistant reply of a session (a finished lane's answer), or
    /// `None` when it has none. Read from the verbatim row: the `content`
    /// column is only filled for user messages (it feeds titles).
    pub fn last_assistant_text(&self, session_id: &str) -> Result<Option<String>, HistoryError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT raw_json FROM messages
             WHERE session_id = ?1 AND role = 'assistant'
             ORDER BY seq DESC",
        )?;
        let rows = stmt.query_map([session_id], |row| row.get::<_, String>(0))?;
        for row in rows {
            let value: serde_json::Value = serde_json::from_str(&row?)?;
            if let Some(text) = crate::content::derive_content_text(value.get("content")) {
                if !text.trim().is_empty() {
                    return Ok(Some(text));
                }
            }
        }
        Ok(None)
    }

    /// Set a session's training-data review status (`""`, `"kept"`, or
    /// `"rejected"`). Errors if the session doesn't exist.
    pub fn set_review_status(&self, session_id: &str, status: &str) -> Result<(), HistoryError> {
        let conn = self.lock()?;
        let changed = conn.execute(
            "UPDATE sessions SET review_status = ?2 WHERE id = ?1",
            rusqlite::params![session_id, status],
        )?;
        if changed == 0 {
            return Err(HistoryError::SessionNotFound(session_id.to_string()));
        }
        Ok(())
    }

    /// A session's training-data review status (`""` when unreviewed). Errors
    /// if the session doesn't exist.
    pub fn review_status(&self, session_id: &str) -> Result<String, HistoryError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT review_status FROM sessions WHERE id = ?1",
            [session_id],
            |row| row.get(0),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => {
                HistoryError::SessionNotFound(session_id.to_string())
            }
            other => other.into(),
        })
    }

    /// Set the review status for many sessions at once (bulk keep/reject from the
    /// dataset builder), in a single transaction. Returns how many rows changed.
    pub fn set_review_status_many(
        &self,
        session_ids: &[String],
        status: &str,
    ) -> Result<usize, HistoryError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let mut changed = 0usize;
        {
            let mut stmt = tx.prepare("UPDATE sessions SET review_status = ?2 WHERE id = ?1")?;
            for id in session_ids {
                changed += stmt.execute(rusqlite::params![id, status])?;
            }
        }
        tx.commit()?;
        Ok(changed)
    }

    /// Record one model call's provider-reported (or fallback-estimated) prompt
    /// and completion tokens. A zero call is a no-op.
    pub fn record_model_usage(
        &self,
        model: &str,
        source: &str,
        prompt_delta: usize,
        completion_delta: usize,
    ) -> Result<(), HistoryError> {
        self.record_model_usage_detailed(
            model,
            source,
            prompt_delta,
            completion_delta,
            &UsageDetail::default(),
        )
    }

    /// Idle age survives process restarts. Side calls and summaries
    /// need not share the session prompt, so cannot refresh its cache.
    pub fn last_turn_age(
        &self,
        session: &str,
    ) -> Result<Option<std::time::Duration>, HistoryError> {
        let timestamp: Option<i64> = self.lock()?.query_row(
            "SELECT MAX(created_at) FROM usage_events WHERE session_id=?1 AND kind='turn'",
            [session],
            |row| row.get(0),
        )?;
        Ok(
            timestamp
                .map(|t| std::time::Duration::from_secs(now().saturating_sub(t).max(0) as u64)),
        )
    }

    /// Record one model call with full attribution: session, call kind, the
    /// cache-read/cache-write split of the prompt, latency, and retry count.
    /// A zero-token call is a no-op.
    pub fn record_model_usage_detailed(
        &self,
        model: &str,
        source: &str,
        prompt_delta: usize,
        completion_delta: usize,
        detail: &UsageDetail<'_>,
    ) -> Result<(), HistoryError> {
        let prompt = prompt_delta as i64;
        let completion = completion_delta as i64;
        if prompt == 0 && completion == 0 {
            return Ok(());
        }
        self.record_model_usage_at(model, source, prompt, completion, detail, now())?;
        Ok(())
    }

    pub(crate) fn record_model_usage_at(
        &self,
        model: &str,
        source: &str,
        prompt_tokens: i64,
        completion_tokens: i64,
        detail: &UsageDetail<'_>,
        created_at: i64,
    ) -> Result<(), HistoryError> {
        let cost_nanos = detail.rate.map(|rate| {
            harness_core::pricing::usd_to_nanos(rate.cost_of_call(
                prompt_tokens.max(0) as usize,
                detail.cached_prompt_tokens,
                detail.cache_write_tokens,
                completion_tokens.max(0) as usize,
            ))
        });
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO usage_events
                 (model, source, prompt_tokens, completion_tokens, created_at,
                  session_id, kind, cached_prompt_tokens, cache_write_tokens,
                  latency_ms, retries, combo, stage, requested_model,
                  request_id, turn_seq, cost_nanos, input_rate, cached_rate,
                  output_rate)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                     ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
            rusqlite::params![
                model,
                source,
                prompt_tokens,
                completion_tokens,
                created_at,
                detail.session_id,
                detail.kind,
                detail.cached_prompt_tokens as i64,
                detail.cache_write_tokens as i64,
                detail.latency_ms.map(|ms| ms as i64),
                detail.retries as i64,
                detail.combo,
                detail.stage,
                detail.requested_model,
                detail.request_id,
                detail.turn_seq,
                cost_nanos,
                detail.rate.map(|r| r.input_cost_per_token),
                detail.rate.map(|r| r
                    .cached_input_cost_per_token
                    .unwrap_or(r.input_cost_per_token)),
                detail.rate.map(|r| r.output_cost_per_token),
            ],
        )?;
        Ok(())
    }

    /// Aggregate cache economics across the ledger: total prompt tokens vs the
    /// portion served from a provider prompt cache and the portion written into
    /// it. All zeros until an endpoint starts reporting cache activity.
    pub fn cache_usage_totals(&self) -> Result<CacheUsageTotals, HistoryError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT COALESCE(SUM(prompt_tokens), 0),
                    COALESCE(SUM(cached_prompt_tokens), 0),
                    COALESCE(SUM(cache_write_tokens), 0)
             FROM usage_events",
            [],
            |row| {
                Ok(CacheUsageTotals {
                    prompt_tokens: row.get(0)?,
                    cached_prompt_tokens: row.get(1)?,
                    cache_write_tokens: row.get(2)?,
                })
            },
        )
        .map_err(HistoryError::from)
    }

    /// Everything attributed to one session: its own turns plus the spend of
    /// every side agent and fleet lane it spawned.
    pub fn usage_for_session(&self, session_id: &str) -> Result<SessionUsage, HistoryError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT COALESCE(SUM(prompt_tokens), 0), COALESCE(SUM(completion_tokens), 0)
             FROM usage_events WHERE session_id = ?1",
            [session_id],
            |row| {
                Ok(SessionUsage {
                    prompt_tokens: row.get(0)?,
                    completion_tokens: row.get(1)?,
                })
            },
        )
        .map_err(HistoryError::from)
    }

    /// One session's spend plus everything its lanes, their lanes, and so
    /// on spent: what a chat cost, subagents included.
    pub fn usage_for_tree(&self, session_id: &str) -> Result<SessionUsage, HistoryError> {
        let conn = self.lock()?;
        conn.query_row(
            "WITH RECURSIVE tree(id) AS (
                 SELECT ?1
                 UNION ALL
                 SELECT s.id FROM sessions s JOIN tree ON s.parent_session = tree.id
             )
             SELECT COALESCE(SUM(prompt_tokens), 0), COALESCE(SUM(completion_tokens), 0)
             FROM usage_events WHERE session_id IN (SELECT id FROM tree)",
            [session_id],
            |row| {
                Ok(SessionUsage {
                    prompt_tokens: row.get(0)?,
                    completion_tokens: row.get(1)?,
                })
            },
        )
        .map_err(HistoryError::from)
    }

    /// A session and every lane beneath it (at any depth), each with the
    /// workspace it ran in — where to look for what the tree spent outside
    /// the token ledger (media generations live in each project's manifest).
    /// Empty when the session doesn't exist.
    pub fn session_tree(&self, session_id: &str) -> Result<Vec<TreeMember>, HistoryError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "WITH RECURSIVE tree(id) AS (
                 SELECT id FROM sessions WHERE id = ?1
                 UNION ALL
                 SELECT s.id FROM sessions s JOIN tree ON s.parent_session = tree.id
             )
             SELECT s.id, s.workspace FROM sessions s JOIN tree ON s.id = tree.id
             ORDER BY s.created_at ASC, s.id ASC",
        )?;
        let rows = stmt.query_map([session_id], |row| {
            Ok(TreeMember {
                id: row.get(0)?,
                workspace: row.get(1)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(HistoryError::from)
    }

    /// A session's tree spend by model — its own calls plus every lane's,
    /// their lanes', and so on — so a chat's cost can be priced per model
    /// while it runs (lanes often run on a cheaper role model).
    pub fn usage_for_tree_by_model(
        &self,
        session_id: &str,
    ) -> Result<Vec<ModelUsage>, HistoryError> {
        self.model_usage_where(
            "WITH RECURSIVE tree(id) AS (
                 SELECT ?1
                 UNION ALL
                 SELECT s.id FROM sessions s JOIN tree ON s.parent_session = tree.id
             )",
            "session_id IN (SELECT id FROM tree)",
            [session_id],
        )
    }

    /// Per-model sums over the rows `filter` selects, busiest first. Calls
    /// whose cost was frozen at write time and calls still waiting on a rate
    /// are summed apart (see [`ModelUsage::cost_nanos`]).
    fn model_usage_where<P: rusqlite::Params>(
        &self,
        prelude: &str,
        filter: &str,
        params: P,
    ) -> Result<Vec<ModelUsage>, HistoryError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&format!(
            "{prelude}
             SELECT model, source, SUM(prompt_tokens), SUM(completion_tokens),
                    SUM(cached_prompt_tokens), SUM(cache_write_tokens),
                    COUNT(*), SUM(cost_nanos)
             FROM usage_events WHERE {filter}
             GROUP BY model, source, cost_nanos IS NULL
             ORDER BY SUM(prompt_tokens + completion_tokens) DESC, model ASC"
        ))?;
        let rows = stmt.query_map(params, |row| {
            Ok(ModelUsage {
                model: row.get(0)?,
                source: row.get(1)?,
                prompt_tokens: row.get(2)?,
                completion_tokens: row.get(3)?,
                cached_prompt_tokens: row.get(4)?,
                cache_write_tokens: row.get(5)?,
                calls: row.get(6)?,
                cost_nanos: row.get(7)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(HistoryError::from)
    }

    /// The per-model usage breakdown, busiest first — every model that has
    /// accumulated usage, with separate prompt and completion counts.
    pub fn model_usage_breakdown(&self) -> Result<Vec<ModelUsage>, HistoryError> {
        self.model_usage_where("", "1", [])
    }

    /// Per-model usage for one local-calendar day (`YYYY-MM-DD`).
    pub fn model_usage_for_day(&self, date: &str) -> Result<Vec<ModelUsage>, HistoryError> {
        self.model_usage_where(
            "",
            "date(created_at, 'unixepoch', 'localtime') = ?1",
            [date],
        )
    }

    /// Daily token totals for `year`, in the machine's local timezone. Days
    /// with no activity are omitted; the UI fills those cells with zero.
    pub fn daily_usage(&self, year: i32) -> Result<Vec<DailyUsage>, HistoryError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT date(created_at, 'unixepoch', 'localtime') AS day,
                    SUM(prompt_tokens), SUM(completion_tokens)
             FROM usage_events
             WHERE strftime('%Y', created_at, 'unixepoch', 'localtime') = ?1
             GROUP BY day
             ORDER BY day ASC",
        )?;
        let year = year.to_string();
        let rows = stmt.query_map([year], |row| {
            Ok(DailyUsage {
                date: row.get(0)?,
                prompt_tokens: row.get(1)?,
                completion_tokens: row.get(2)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(HistoryError::from)
    }

    /// Total model throughput represented by the per-model ledger.
    pub fn total_model_tokens(&self) -> Result<i64, HistoryError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT COALESCE(SUM(prompt_tokens + completion_tokens), 0)
             FROM usage_events",
            [],
            |row| row.get(0),
        )
        .map_err(HistoryError::from)
    }

    /// Export a session's transcript as JSONL (one verbatim message per line).
    pub fn export_jsonl(&self, session_id: &str) -> Result<String, HistoryError> {
        let messages = self.messages(session_id)?;
        let mut out = String::new();
        for msg in &messages {
            out.push_str(&serde_json::to_string(msg)?);
            out.push('\n');
        }
        Ok(out)
    }

    /// Export one or more sessions as chat-completions fine-tuning data, in the
    /// shape Oxen.ai expects: one JSON object per line, each a single
    /// conversation under a `messages` key —
    /// `{"messages":[{"role":"system","content":"…"}, …]}`.
    ///
    /// Each session becomes one conversation. Messages are normalized for
    /// training: multimodal content arrays are flattened to their text (image
    /// parts dropped). When `include_tools` is false, tool-result messages are
    /// omitted and assistant `tool_calls` are stripped, leaving a clean
    /// text-only dialogue; when true, `tool_calls` and tool results are
    /// preserved so the data can teach tool use. Sessions with no usable
    /// messages are skipped, so the output never has blank conversations.
    ///
    /// Buffers the whole file in memory; prefer
    /// [`Self::export_chat_completions_to`] when the destination is a file.
    pub fn export_chat_completions(
        &self,
        session_ids: &[String],
        include_tools: bool,
    ) -> Result<String, HistoryError> {
        let mut out = Vec::new();
        self.export_chat_completions_to(&mut out, session_ids, include_tools)?;
        Ok(String::from_utf8(out)?)
    }

    /// [`Self::export_chat_completions`], streamed: each session is loaded,
    /// normalized, and written as one line before the next is read, so the
    /// peak footprint is a single transcript rather than the whole dataset —
    /// exporting every chat in a long history to a file no longer means
    /// holding the entire JSONL as one string first. Returns the number of
    /// conversations written (the line count). The writer is not flushed;
    /// the caller owns that, along with whatever buffering it wants.
    pub fn export_chat_completions_to<W: std::io::Write>(
        &self,
        out: &mut W,
        session_ids: &[String],
        include_tools: bool,
    ) -> Result<usize, HistoryError> {
        let mut written = 0;
        for sid in session_ids {
            let messages = self.messages(sid)?;
            if let Some(conversation) =
                crate::export::conversation_from_messages(&messages, include_tools)
            {
                let line = serde_json::json!({ "messages": conversation });
                serde_json::to_writer(&mut *out, &line)?;
                out.write_all(b"\n")?;
                written += 1;
            }
        }
        Ok(written)
    }

    /// How many sessions were imported from `source` (for the import panel's
    /// "already imported" count).
    pub fn imported_count(&self, source: &str) -> Result<i64, HistoryError> {
        let conn = self.lock()?;
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM sessions WHERE source = ?1",
            [source],
            |row| row.get(0),
        )?)
    }

    /// Import conversations from another tool's local logs, deduping against
    /// prior imports by `(source, source_ref)` in one transaction.
    ///
    /// A conversation whose ref was never seen becomes a new session; one that
    /// grew since the last import (the source tool kept chatting) has its
    /// messages replaced in full, keeping the session id and any review status
    /// already assigned; an unchanged one is skipped.
    ///
    /// One transaction for the whole slice; a full import of another tool's
    /// history should go through [`Self::import_conversations_iter`], which
    /// feeds this in bounded batches.
    pub fn import_conversations(
        &self,
        source: &str,
        conversations: &[crate::import::ImportedConversation],
    ) -> Result<crate::import::ImportReport, HistoryError> {
        use rusqlite::OptionalExtension;
        let mut report = crate::import::ImportReport::default();
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        for conv in conversations {
            let existing: Option<(String, i64)> = tx
                .query_row(
                    "SELECT s.id,
                            (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id)
                     FROM sessions s WHERE s.source = ?1 AND s.source_ref = ?2",
                    rusqlite::params![source, conv.source_ref],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let session_id = match existing {
                Some((_, count)) if conv.messages.len() as i64 <= count => {
                    report.skipped += 1;
                    continue;
                }
                Some((id, _)) => {
                    tx.execute("DELETE FROM messages WHERE session_id = ?1", [&id])?;
                    tx.execute(
                        "UPDATE sessions SET workspace = ?2, model = ?3 WHERE id = ?1",
                        rusqlite::params![id, conv.workspace, conv.model],
                    )?;
                    report.updated += 1;
                    id
                }
                None => {
                    let id = uuid::Uuid::new_v4().to_string();
                    tx.execute(
                        "INSERT INTO sessions
                             (id, workspace, model, created_at, source, source_ref)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        rusqlite::params![
                            id,
                            conv.workspace,
                            conv.model,
                            conv.created_at,
                            source,
                            conv.source_ref
                        ],
                    )?;
                    report.imported += 1;
                    id
                }
            };
            let mut stmt = tx.prepare_cached(
                "INSERT INTO messages (session_id, seq, role, content, raw_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for (seq, msg) in conv.messages.iter().enumerate() {
                let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
                let content = crate::content::derive_content_text(msg.get("content"));
                stmt.execute(rusqlite::params![
                    session_id,
                    seq as i64,
                    role,
                    content,
                    serde_json::to_string(msg)?,
                    conv.created_at
                ])?;
            }
        }
        tx.commit()?;
        Ok(report)
    }

    /// [`Self::import_conversations`] over a lazy source, committed in
    /// batches of [`IMPORT_BATCH`]. Each batch is parsed, persisted, and
    /// dropped before the next is pulled, so importing a large history costs
    /// one batch of transcripts in memory rather than all of them, and the
    /// store lock is released between batches (the parse happens outside
    /// it). Batches keep transaction count low without pinning much: the
    /// dedup key is `(source, source_ref)`, so the result is the same
    /// whatever order conversations arrive in or how they are chunked. The
    /// report is the sum over batches. A batch that fails to commit ends the
    /// import with that error; earlier batches stay committed, and a rescan
    /// picks up where it left off by the usual dedup.
    pub fn import_conversations_iter<I>(
        &self,
        source: &str,
        conversations: I,
    ) -> Result<crate::import::ImportReport, HistoryError>
    where
        I: IntoIterator<Item = crate::import::ImportedConversation>,
    {
        let mut total = crate::import::ImportReport::default();
        let mut batch = Vec::with_capacity(IMPORT_BATCH);
        let mut flush = |batch: &mut Vec<crate::import::ImportedConversation>| {
            if batch.is_empty() {
                return Ok(());
            }
            let report = self.import_conversations(source, batch)?;
            total.imported += report.imported;
            total.updated += report.updated;
            total.skipped += report.skipped;
            batch.clear();
            Ok::<(), HistoryError>(())
        };
        for conv in conversations {
            batch.push(conv);
            if batch.len() >= IMPORT_BATCH {
                flush(&mut batch)?;
            }
        }
        flush(&mut batch)?;
        Ok(total)
    }
}

fn append_message_row(
    conn: &Connection,
    session_id: &str,
    role: &str,
    content: Option<&str>,
    raw_json: &str,
    synthetic: bool,
) -> Result<i64, HistoryError> {
    let exists: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sessions WHERE id = ?1",
        [session_id],
        |row| row.get(0),
    )?;
    if exists == 0 {
        return Err(HistoryError::SessionNotFound(session_id.to_string()));
    }
    let next_seq: i64 = conn.query_row(
        "SELECT COALESCE(MAX(seq), -1) + 1 FROM messages WHERE session_id = ?1",
        [session_id],
        |row| row.get(0),
    )?;
    conn.execute(
        "INSERT INTO messages (session_id, seq, role, content, raw_json, created_at, synthetic)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            session_id,
            next_seq,
            role,
            content,
            raw_json,
            now(),
            synthetic
        ],
    )?;
    Ok(next_seq)
}

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn poisoned_connection_returns_errors_without_accessing_state() {
        let store = HistoryStore::open_in_memory().unwrap();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = store.conn.lock().unwrap();
            panic!("simulate a failed database operation");
        }));
        let read = store.list_sessions().unwrap_err().to_string();
        assert!(read.contains("history store"), "{read}");
        assert!(read.contains("restart"), "{read}");
        assert!(store.create_session(&SessionMeta::default()).is_err());
        assert!(store
            .export_chat_completions(&["session".into()], true)
            .is_err());
    }

    use super::*;
    use harness_core::Message;

    fn store() -> HistoryStore {
        HistoryStore::open_in_memory().unwrap()
    }

    fn meta() -> SessionMeta {
        SessionMeta {
            workspace: "/tmp/proj".into(),
            model: "claude-opus-4-8".into(),
            ..Default::default()
        }
    }

    #[test]
    fn open_on_a_local_filesystem_uses_wal_journaling() {
        let dir = tempfile::tempdir().unwrap();
        let store = HistoryStore::open(dir.path().join("history.sqlite")).unwrap();
        let mode: String = store
            .lock()
            .unwrap()
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        assert_eq!(mode.to_lowercase(), "wal");
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        assert_eq!(mode.to_lowercase(), "delete");
    }

    #[test]
    fn import_dedups_by_source_ref_and_reimports_grown_conversations() {
        use crate::import::{ImportReport, ImportedConversation};
        let store = store();
        let mut conv = ImportedConversation {
            source_ref: "ext-1".into(),
            workspace: "/Users/me/proj".into(),
            model: "claude-fable-5".into(),
            created_at: 1_784_570_751,
            messages: vec![
                serde_json::json!({"role": "user", "content": "hi"}),
                serde_json::json!({"role": "assistant", "content": "hello"}),
            ],
        };

        let first = store
            .import_conversations("claude-code", std::slice::from_ref(&conv))
            .unwrap();
        assert_eq!(
            first,
            ImportReport {
                imported: 1,
                updated: 0,
                skipped: 0
            }
        );
        assert_eq!(store.imported_count("claude-code").unwrap(), 1);

        let sessions = store.list_sessions().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].source, "claude-code");
        assert_eq!(sessions[0].title.as_deref(), Some("hi"));
        let session_id = sessions[0].id.clone();
        store.set_review_status(&session_id, "kept").unwrap();

        // Unchanged conversation on rescan: skipped, nothing duplicated.
        let again = store
            .import_conversations("claude-code", std::slice::from_ref(&conv))
            .unwrap();
        assert_eq!(
            again,
            ImportReport {
                imported: 0,
                updated: 0,
                skipped: 1
            }
        );

        // The source kept chatting: messages replaced in full, same session id
        // and review status.
        conv.messages
            .push(serde_json::json!({"role": "user", "content": "more"}));
        conv.messages
            .push(serde_json::json!({"role": "assistant", "content": "sure"}));
        let grown = store
            .import_conversations("claude-code", std::slice::from_ref(&conv))
            .unwrap();
        assert_eq!(
            grown,
            ImportReport {
                imported: 0,
                updated: 1,
                skipped: 0
            }
        );
        let sessions = store.list_sessions().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, session_id);
        assert_eq!(sessions[0].message_count, 4);
        assert_eq!(sessions[0].review_status, "kept");
    }

    #[test]
    fn export_carries_reasoning_through() {
        let store = store();
        let conv = crate::import::ImportedConversation {
            source_ref: "ext-2".into(),
            workspace: String::new(),
            model: "cursor".into(),
            created_at: 0,
            messages: vec![
                serde_json::json!({"role": "user", "content": "why?"}),
                serde_json::json!({"role": "assistant", "content": "because", "reasoning": "thinking it over"}),
                serde_json::json!({"role": "user", "content": "and then?"}),
                serde_json::json!({"role": "assistant", "content": "the end", "kept_reasoning": {
                    "author": "deepseek-v4", "field": "reasoning_content", "text": "wrapping up"}}),
            ],
        };
        store.import_conversations("cursor", &[conv]).unwrap();
        let id = store.list_sessions().unwrap()[0].id.clone();
        let jsonl = store.export_chat_completions(&[id], true).unwrap();
        let line: serde_json::Value = serde_json::from_str(jsonl.lines().next().unwrap()).unwrap();
        assert_eq!(line["messages"][1]["reasoning"], "thinking it over");
        assert_eq!(
            line["messages"][3],
            serde_json::json!({"role": "assistant", "content": "the end", "reasoning": "wrapping up"})
        );
    }

    #[test]
    fn append_and_read_back_in_order() {
        let store = store();
        let session = store.create_session(&meta()).unwrap();

        store
            .append_message(&session, &Message::system("be helpful"))
            .unwrap();
        store
            .append_message(&session, &Message::user("hi"))
            .unwrap();

        let msgs = store.messages(&session).unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[1]["content"], "hi");
    }

    #[test]
    fn compact_context_checkpoint_round_trips_with_later_messages() {
        let store = store();
        let session = store.create_session(&meta()).unwrap();
        store
            .append_message(&session, &Message::user("old"))
            .unwrap();
        store
            .save_context_snapshot(&session, 0, &vec![Message::user("summary")])
            .unwrap();
        store
            .append_message(&session, &Message::assistant("new"))
            .unwrap();

        let (seq, compact): (i64, Vec<Message>) =
            store.context_snapshot(&session).unwrap().unwrap();
        let later: Vec<Message> = store.messages_typed_after(&session, seq).unwrap();
        assert_eq!(seq, 0);
        assert_eq!(compact[0].content, "summary");
        assert_eq!(later[0].content, "new");
    }

    #[test]
    fn typed_session_state_round_trips_and_is_scoped_by_key() {
        let store = HistoryStore::open_in_memory().unwrap();
        let session = store.create_session(&SessionMeta::default()).unwrap();
        let state = vec!["no-unwrap".to_string(), "no-force-push".to_string()];

        assert_eq!(
            store
                .session_state::<Vec<String>>(&session, "rule_history")
                .unwrap(),
            None
        );
        store
            .save_session_state(&session, "rule_history", &state)
            .unwrap();

        assert_eq!(
            store
                .session_state::<Vec<String>>(&session, "rule_history")
                .unwrap(),
            Some(state)
        );
        assert_eq!(
            store
                .session_state::<Vec<String>>(&session, "other")
                .unwrap(),
            None
        );
    }

    #[test]
    fn clear_session_state_removes_only_that_key_and_is_idempotent() {
        let store = HistoryStore::open_in_memory().unwrap();
        let session = store.create_session(&SessionMeta::default()).unwrap();
        store.save_session_state(&session, "a", &1).unwrap();
        store.save_session_state(&session, "b", &2).unwrap();

        store.clear_session_state(&session, "a").unwrap();
        store.clear_session_state(&session, "a").unwrap();

        assert_eq!(store.session_state::<i64>(&session, "a").unwrap(), None);
        assert_eq!(store.session_state::<i64>(&session, "b").unwrap(), Some(2));
    }

    #[test]
    fn thread_rows_carry_freshness_and_marks() {
        let store = store();
        let session = store.create_session(&meta()).unwrap();
        store
            .append_message(&session, &Message::user("fix the bug"))
            .unwrap();
        store
            .append_message(&session, &Message::assistant("done"))
            .unwrap();
        store.set_review_status(&session, "kept").unwrap();

        let rows = store.thread_rows().unwrap();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.id, session);
        assert_eq!(row.title, "fix the bug");
        assert_eq!(row.message_count, 2);
        assert_eq!(row.last_role, "assistant");
        assert_eq!(row.last_reply, "done");
        assert!(row.last_activity_at > 0);
        assert_eq!(row.review_status, "kept");
        // Never finished, never opened since the marks existed: zero, not NULL.
        assert_eq!(row.finished_at, 0);
        assert_eq!(row.seen_at, 0);

        store
            .save_session_state(&session, SEEN_STATE, &1_753_000_000_i64)
            .unwrap();
        // A mark written by an older build (with a closing note) still reads.
        store
            .save_session_state(
                &session,
                FINISHED_STATE,
                &serde_json::json!({"settled_at": 1_753_000_100, "note": "old"}),
            )
            .unwrap();
        let row = &store.thread_rows().unwrap()[0];
        assert_eq!(row.seen_at, 1_753_000_000);
        assert_eq!(row.finished_at, 1_753_000_100);
    }

    #[test]
    fn thread_rows_skip_untitled_and_imported_sessions() {
        let store = store();
        // A session opened but never used: no user turn, so no row.
        let empty = store.create_session(&meta()).unwrap();
        assert_eq!(
            store.resumable_workspace(&empty).unwrap(),
            std::path::Path::new(&meta().workspace)
        );
        let child = store
            .create_session(&SessionMeta {
                parent_session: empty,
                ..meta()
            })
            .unwrap();
        assert!(matches!(
            store.resumable_workspace(&child),
            Err(HistoryError::SessionNotFound(_))
        ));
        // An imported transcript: another tool's history, not ours to finish.
        let conv = crate::import::ImportedConversation {
            source_ref: "ext-1".into(),
            workspace: "/w".into(),
            model: "m".into(),
            created_at: 1,
            messages: vec![serde_json::json!({"role": "user", "content": "hi"})],
        };
        store.import_conversations("claude-code", &[conv]).unwrap();
        let imported = &store.list_sessions().unwrap()[0].id;
        assert!(matches!(
            store.resumable_workspace(imported),
            Err(HistoryError::SessionNotFound(_))
        ));

        assert!(store.thread_rows().unwrap().is_empty());
    }

    #[test]
    fn thread_rows_flag_a_transcript_stopped_mid_turn() {
        let store = store();
        let session = store.create_session(&meta()).unwrap();
        store
            .append_message(&session, &Message::user("start big refactor"))
            .unwrap();

        let rows = store.thread_rows().unwrap();
        // Ends on a user message — the reply never arrived.
        assert_eq!(rows[0].last_role, "user");
    }

    #[test]
    fn seq_increments_per_session() {
        let store = store();
        let session = store.create_session(&meta()).unwrap();
        let s0 = store.append_message(&session, &Message::user("a")).unwrap();
        let s1 = store.append_message(&session, &Message::user("b")).unwrap();
        assert_eq!((s0, s1), (0, 1));
    }

    #[test]
    fn stores_tool_calls_verbatim() {
        let store = store();
        let session = store.create_session(&meta()).unwrap();
        // A rich assistant message with tool_calls is preserved exactly.
        let assistant = serde_json::json!({
            "role": "assistant",
            "content": null,
            "tool_calls": [{
                "id": "call_1",
                "type": "function",
                "function": { "name": "read_file", "arguments": "{\"path\":\"a.rs\"}" }
            }]
        });
        store.append_message(&session, &assistant).unwrap();

        let msgs = store.messages(&session).unwrap();
        assert_eq!(msgs[0]["tool_calls"][0]["function"]["name"], "read_file");
    }

    #[test]
    fn export_chat_completions_groups_one_conversation_per_line() {
        let store = store();
        let session = store.create_session(&meta()).unwrap();
        store
            .append_message(&session, &Message::system("be helpful"))
            .unwrap();
        store
            .append_message(&session, &Message::user("hi"))
            .unwrap();
        store
            .append_message(&session, &Message::assistant("hello"))
            .unwrap();

        let out = store
            .export_chat_completions(std::slice::from_ref(&session), false)
            .unwrap();
        // One conversation → one JSONL line.
        assert_eq!(out.lines().count(), 1);
        let row: serde_json::Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
        let msgs = row["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[2]["content"], "hello");
    }

    #[test]
    fn export_flattens_multimodal_user_message_and_drops_image_data() {
        let store = store();
        let session = store.create_session(&meta()).unwrap();
        // A user message with an attached image serializes content as a Parts
        // array; the training export must keep the typed text and drop the image.
        store
            .append_message(
                &session,
                &serde_json::json!({
                    "role": "user",
                    "content": [
                        {"type": "text", "text": "what is in this image?"},
                        {"type": "image_url", "image_url": {"url": "data:image/png;base64,SECRETPIXELS"}}
                    ]
                }),
            )
            .unwrap();
        store
            .append_message(&session, &Message::assistant("a cat"))
            .unwrap();

        let out = store
            .export_chat_completions(std::slice::from_ref(&session), true)
            .unwrap();
        let row: serde_json::Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
        let msgs = row["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[0]["content"], "what is in this image?");
        // The base64 image bytes must never reach the fine-tuning dataset.
        assert!(
            !out.contains("SECRETPIXELS") && !out.contains("image_url"),
            "image data leaked into the training export: {out}"
        );
    }

    #[test]
    fn export_chat_completions_handles_tools_per_flag() {
        let store = store();
        let session = store.create_session(&meta()).unwrap();
        store
            .append_message(&session, &Message::user("read it"))
            .unwrap();
        store
            .append_message(
                &session,
                &serde_json::json!({
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": { "name": "read_file", "arguments": "{}" }
                    }]
                }),
            )
            .unwrap();
        store
            .append_message(
                &session,
                &serde_json::json!({ "role": "tool", "tool_call_id": "call_1", "content": "file body" }),
            )
            .unwrap();
        store
            .append_message(&session, &Message::assistant("done"))
            .unwrap();

        // Without tools: the tool result is dropped and the empty tool-call-only
        // assistant turn carries no content, so only user + final assistant remain.
        let stripped = store
            .export_chat_completions(std::slice::from_ref(&session), false)
            .unwrap();
        let row: serde_json::Value =
            serde_json::from_str(stripped.lines().next().unwrap()).unwrap();
        let msgs = row["messages"].as_array().unwrap();
        assert!(msgs.iter().all(|m| m["role"] != "tool"));
        assert!(msgs.iter().all(|m| m.get("tool_calls").is_none()));

        // With tools: tool_calls and the tool result are preserved.
        let full = store
            .export_chat_completions(std::slice::from_ref(&session), true)
            .unwrap();
        let row: serde_json::Value = serde_json::from_str(full.lines().next().unwrap()).unwrap();
        let msgs = row["messages"].as_array().unwrap();
        assert!(msgs
            .iter()
            .any(|m| m["role"] == "tool" && m["tool_call_id"] == "call_1"));
        assert!(msgs.iter().any(|m| m.get("tool_calls").is_some()));
    }

    #[test]
    fn export_chat_completions_skips_conversations_without_a_turn_pair() {
        let store = store();
        // System prompt only — no user/assistant exchange, so it's skipped.
        let bare = store.create_session(&meta()).unwrap();
        store
            .append_message(&bare, &Message::system("be helpful"))
            .unwrap();

        let out = store.export_chat_completions(&[bare], false).unwrap();
        assert_eq!(out.lines().count(), 0);
    }

    #[test]
    fn export_jsonl_has_one_line_per_message() {
        let store = store();
        let session = store.create_session(&meta()).unwrap();
        store
            .append_message(&session, &Message::user("one"))
            .unwrap();
        store
            .append_message(&session, &Message::assistant("two"))
            .unwrap();

        let jsonl = store.export_jsonl(&session).unwrap();
        assert_eq!(jsonl.lines().count(), 2);
    }

    #[test]
    fn session_meta_round_trips_and_errors_when_missing() {
        let store = store();
        let session = store.create_session(&meta()).unwrap();
        let loaded = store.session_meta(&session).unwrap();
        assert_eq!(loaded.workspace, "/tmp/proj");
        assert_eq!(loaded.model, "claude-opus-4-8");

        let err = store.session_meta("does-not-exist").unwrap_err();
        assert!(matches!(err, HistoryError::SessionNotFound(_)));
    }

    #[test]
    fn a_model_switch_is_recorded_on_the_session_row() {
        let store = store();
        let session = store.create_session(&meta()).unwrap();
        let other = store.create_session(&meta()).unwrap();

        let gpt = SessionEndpoint {
            model: "gpt-5",
            base_url: "https://hub.example/api/ai",
            mode: MODE_CLOUD,
            context_window: Some(400_000),
        };
        store.set_session_model(&session, &gpt).unwrap();

        let switched = store.session_meta(&session).unwrap();
        assert_eq!(switched.model, "gpt-5");
        assert_eq!(switched.base_url, "https://hub.example/api/ai");
        assert_eq!(switched.mode, MODE_CLOUD);
        assert_eq!(switched.context_window, Some(400_000));
        // Only that chat moved.
        assert_eq!(store.session_meta(&other).unwrap().model, "claude-opus-4-8");

        let err = store.set_session_model("does-not-exist", &gpt).unwrap_err();
        assert!(matches!(err, HistoryError::SessionNotFound(_)));
    }

    #[test]
    fn a_users_name_for_a_session_outranks_its_first_message_until_cleared() {
        let store = store();
        let id = store.create_session(&meta()).unwrap();
        store
            .append_message(&id, &Message::user("fix the flaky parser test"))
            .unwrap();

        store.rename_session(&id, "  Parser flake  ").unwrap();
        assert_eq!(
            store.list_sessions().unwrap()[0].title.as_deref(),
            Some("Parser flake")
        );
        assert_eq!(store.thread_rows().unwrap()[0].title, "Parser flake");

        // A blank name means "title yourself again".
        store.rename_session(&id, "   ").unwrap();
        assert_eq!(
            store.list_sessions().unwrap()[0].title.as_deref(),
            Some("fix the flaky parser test")
        );
        assert_eq!(
            store.thread_rows().unwrap()[0].title,
            "fix the flaky parser test"
        );

        // A name never lists a chat that has no user turn.
        let fresh = store.create_session(&meta()).unwrap();
        store.rename_session(&fresh, "Not yet").unwrap();
        assert!(store.list_sessions().unwrap().iter().all(|s| s.id != fresh));
    }

    #[test]
    fn list_sessions_titles_by_first_user_message_and_skips_empty() {
        let store = store();

        // An untouched session (system prompt only) is omitted from the list.
        let empty = store.create_session(&meta()).unwrap();
        store
            .append_message(&empty, &Message::system("be helpful"))
            .unwrap();

        // A used session is listed and titled by its first user message.
        let used = store.create_session(&meta()).unwrap();
        store
            .append_message(&used, &Message::system("be helpful"))
            .unwrap();
        store
            .append_message(&used, &Message::user("build a parser"))
            .unwrap();
        store
            .append_message(&used, &Message::user("now add tests"))
            .unwrap();

        let sessions = store.list_sessions().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, used);
        assert_eq!(sessions[0].title.as_deref(), Some("build a parser"));
        assert_eq!(sessions[0].message_count, 3);
    }

    #[test]
    fn workspace_last_used_tracks_newest_message_per_workspace() {
        let store = store();

        // A message-less session falls back to its creation time.
        let idle = store.create_session(&meta()).unwrap();
        let mut other = meta();
        other.workspace = "/tmp/other".into();
        let busy = store.create_session(&other).unwrap();
        store
            .append_message(&busy, &Message::user("hello"))
            .unwrap();

        // Pin timestamps directly so the assertion doesn't depend on the wall clock.
        {
            let conn = store.lock().unwrap();
            conn.execute(
                "UPDATE sessions SET created_at = 100 WHERE id = ?1",
                rusqlite::params![idle],
            )
            .unwrap();
            conn.execute(
                "UPDATE messages SET created_at = 200 WHERE session_id = ?1",
                rusqlite::params![busy],
            )
            .unwrap();
        }

        let used = store.workspace_last_used().unwrap();
        assert_eq!(used.get("/tmp/proj").copied(), Some(100));
        assert_eq!(used.get("/tmp/other").copied(), Some(200));
    }

    #[test]
    fn session_counts_by_workspace_matches_the_listed_native_chats() {
        use crate::import::ImportedConversation;
        let store = store();
        let chat = |workspace: &str, prompt: &str| {
            let mut m = meta();
            m.workspace = workspace.into();
            let id = store.create_session(&m).unwrap();
            store.append_message(&id, &Message::user(prompt)).unwrap();
            id
        };
        chat("/tmp/a", "one");
        chat("/tmp/a", "two");
        chat("/tmp/b", "three");
        // Opened but never used: no user turn, so not a chat the list shows.
        let mut blank = meta();
        blank.workspace = "/tmp/blank".into();
        store.create_session(&blank).unwrap();
        // An imported transcript keeps its source tool's cwd — not a project.
        store
            .import_conversations(
                "claude-code",
                &[ImportedConversation {
                    source_ref: "ext-1".into(),
                    workspace: "/tmp/imported".into(),
                    model: "m".into(),
                    created_at: 10,
                    messages: vec![
                        serde_json::json!({"role": "user", "content": "hi"}),
                        serde_json::json!({"role": "assistant", "content": "hello"}),
                    ],
                }],
            )
            .unwrap();

        let counts = store.session_counts_by_workspace().unwrap();
        assert_eq!(counts.get("/tmp/a"), Some(&2));
        assert_eq!(counts.get("/tmp/b"), Some(&1));
        assert_eq!(counts.get("/tmp/blank"), None);
        assert_eq!(counts.get("/tmp/imported"), None);

        // Exactly what tallying `list_sessions` by hand used to produce.
        let mut by_hand = std::collections::HashMap::new();
        for s in store.list_sessions().unwrap() {
            if s.source.is_empty() {
                *by_hand.entry(s.workspace).or_insert(0usize) += 1;
            }
        }
        assert_eq!(counts, by_hand);
    }

    #[test]
    fn list_titles_and_previews_are_clipped_in_sql() {
        let store = store();
        let id = store.create_session(&meta()).unwrap();
        // A multi-byte character makes sure the clip counts characters, not
        // bytes — SQLite's substr() on TEXT is character-based.
        let long = "é".repeat(TITLE_CHARS * 5);
        store.append_message(&id, &Message::user(&long)).unwrap();
        store
            .append_message(&id, &Message::assistant(&long))
            .unwrap();

        let listed = store.list_sessions().unwrap();
        let title = listed[0].title.as_deref().unwrap();
        assert_eq!(title.chars().count(), TITLE_CHARS);
        assert!(long.starts_with(title));

        let threads = store.thread_rows().unwrap();
        assert_eq!(threads[0].title.chars().count(), TITLE_CHARS);
        assert_eq!(threads[0].last_reply.chars().count(), PREVIEW_CHARS);

        let turns = store.user_turns(&id).unwrap();
        assert_eq!(turns[0].1.chars().count(), PREVIEW_CHARS);

        // Short titles come through whole — clipping never pads or truncates
        // anything that already fits.
        let short = store.create_session(&meta()).unwrap();
        store
            .append_message(&short, &Message::user("fits"))
            .unwrap();
        let listed = store.list_sessions().unwrap();
        let row = listed.iter().find(|s| s.id == short).unwrap();
        assert_eq!(row.title.as_deref(), Some("fits"));
    }

    #[test]
    fn export_writer_form_matches_the_string_form_byte_for_byte() {
        let store = store();
        let mut ids = Vec::new();
        for (prompt, reply) in [("hi", "hello"), ("what's 2+2?", "4"), ("bye", "see you")] {
            let id = store.create_session(&meta()).unwrap();
            store
                .append_message(&id, &Message::system("be helpful"))
                .unwrap();
            store.append_message(&id, &Message::user(prompt)).unwrap();
            store
                .append_message(&id, &Message::assistant(reply))
                .unwrap();
            ids.push(id);
        }
        // One without an exchange: skipped by both forms.
        let bare = store.create_session(&meta()).unwrap();
        store
            .append_message(&bare, &Message::user("unanswered"))
            .unwrap();
        ids.push(bare);

        for include_tools in [false, true] {
            let string_form = store.export_chat_completions(&ids, include_tools).unwrap();
            let mut streamed = Vec::new();
            let count = store
                .export_chat_completions_to(&mut streamed, &ids, include_tools)
                .unwrap();
            assert_eq!(count, 3);
            assert_eq!(streamed, string_form.as_bytes());
            assert_eq!(string_form.lines().count(), count);
        }
    }

    #[test]
    fn import_conversations_iter_batches_and_sums_reports() {
        use crate::import::{ImportReport, ImportedConversation};
        let store = store();
        let conv = |n: usize, replies: usize| ImportedConversation {
            source_ref: format!("ext-{n}"),
            workspace: "/Users/me/proj".into(),
            model: "m".into(),
            created_at: n as i64,
            messages: std::iter::once(serde_json::json!({"role": "user", "content": "hi"}))
                .chain(
                    (0..replies)
                        .map(|_| serde_json::json!({"role": "assistant", "content": "hello"})),
                )
                .collect(),
        };
        // More than two batches' worth, with a ragged tail.
        let total = IMPORT_BATCH * 2 + 7;

        let first = store
            .import_conversations_iter("claude-code", (0..total).map(|n| conv(n, 1)))
            .unwrap();
        assert_eq!(
            first,
            ImportReport {
                imported: total,
                updated: 0,
                skipped: 0
            }
        );
        assert_eq!(store.imported_count("claude-code").unwrap(), total as i64);

        // A rescan where only the first few grew: dedup is by source_ref, so
        // batching and arrival order change nothing about the outcome.
        let grown = 3;
        let again = store
            .import_conversations_iter(
                "claude-code",
                (0..total)
                    .rev()
                    .map(|n| conv(n, if n < grown { 2 } else { 1 })),
            )
            .unwrap();
        assert_eq!(
            again,
            ImportReport {
                imported: 0,
                updated: grown,
                skipped: total - grown
            }
        );
        assert_eq!(store.imported_count("claude-code").unwrap(), total as i64);

        // An empty source is a no-op, not an error.
        let none = store
            .import_conversations_iter("claude-code", std::iter::empty())
            .unwrap();
        assert_eq!(none, ImportReport::default());
    }

    #[test]
    fn append_to_unknown_session_errors() {
        let store = store();
        let err = store
            .append_message("nope", &Message::user("x"))
            .unwrap_err();
        assert!(matches!(err, HistoryError::SessionNotFound(_)));
    }

    #[test]
    fn persists_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.sqlite");
        let session = {
            let store = HistoryStore::open(&path).unwrap();
            let session = store.create_session(&meta()).unwrap();
            store
                .append_message(&session, &Message::user("durable"))
                .unwrap();
            session
        };

        let reopened = HistoryStore::open(&path).unwrap();
        let msgs = reopened.messages(&session).unwrap();
        assert_eq!(msgs[0]["content"], "durable");
    }

    #[test]
    fn delete_session_removes_it_and_its_messages() {
        let store = store();
        let session = store.create_session(&meta()).unwrap();
        store
            .append_message(&session, &Message::user("hello"))
            .unwrap();
        assert_eq!(store.list_sessions().unwrap().len(), 1);

        store.delete_session(&session).unwrap();
        assert!(store.list_sessions().unwrap().is_empty());
        assert!(store.messages(&session).unwrap().is_empty());
        // Idempotent: deleting again is fine.
        store.delete_session(&session).unwrap();
    }

    #[test]
    fn meta_counter_starts_absent_then_adds_and_sets() {
        let store = store();
        // Absent until first written.
        assert_eq!(store.meta_get_i64("total_tokens_used").unwrap(), None);
        // Add creates it at the delta and returns the new total.
        assert_eq!(store.meta_add_i64("total_tokens_used", 100).unwrap(), 100);
        assert_eq!(store.meta_add_i64("total_tokens_used", 50).unwrap(), 150);
        assert_eq!(store.meta_get_i64("total_tokens_used").unwrap(), Some(150));
        // Set overwrites to an absolute value.
        store.meta_set_i64("total_tokens_used", 7).unwrap();
        assert_eq!(store.meta_get_i64("total_tokens_used").unwrap(), Some(7));
    }

    #[test]
    fn model_usage_accumulates_per_model_and_aggregates() {
        let store = store();
        // No usage recorded yet: empty breakdown, zero grand total.
        assert!(store.model_usage_breakdown().unwrap().is_empty());
        assert_eq!(store.total_model_tokens().unwrap(), 0);

        // Two turns on model A and one on model B accumulate per model.
        store
            .record_model_usage("claude-opus-4-8", "oxen_cloud", 1000, 200)
            .unwrap();
        store
            .record_model_usage("claude-opus-4-8", "oxen_cloud", 500, 100)
            .unwrap();
        store
            .record_model_usage("gemini-2-5-flash", "oxen_cloud", 2000, 400)
            .unwrap();

        let breakdown = store.model_usage_breakdown().unwrap();
        assert_eq!(breakdown.len(), 2);
        // Ordered by total throughput, busiest first.
        assert_eq!(breakdown[0].model, "gemini-2-5-flash");
        assert_eq!(breakdown[1].model, "claude-opus-4-8");
        assert_eq!(breakdown[1].prompt_tokens, 1500);
        assert_eq!(breakdown[1].completion_tokens, 300);

        assert_eq!(store.total_model_tokens().unwrap(), 4200);
    }

    #[test]
    fn record_model_usage_ignores_empty_calls() {
        let store = store();
        store.record_model_usage("m", "unpriced", 0, 0).unwrap();
        assert!(store.model_usage_breakdown().unwrap().is_empty());
    }

    #[test]
    fn a_sessions_tree_usage_rolls_up_its_lanes() {
        let store = store();
        let root = store.create_session(&SessionMeta::default()).unwrap();
        let lane = store
            .create_session(&SessionMeta {
                parent_session: root.clone(),
                ..Default::default()
            })
            .unwrap();
        let leaf = store
            .create_session(&SessionMeta {
                parent_session: lane.clone(),
                ..Default::default()
            })
            .unwrap();
        for (session, prompt) in [(&root, 100), (&lane, 10), (&leaf, 1)] {
            store
                .record_model_usage_detailed(
                    "m",
                    "oxen_cloud",
                    prompt,
                    1,
                    &UsageDetail {
                        session_id: session,
                        kind: "turn",
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        assert_eq!(store.usage_for_session(&root).unwrap().prompt_tokens, 100);
        assert_eq!(store.usage_for_tree(&root).unwrap().prompt_tokens, 111);
        assert_eq!(store.usage_for_tree(&root).unwrap().completion_tokens, 3);
        assert_eq!(store.usage_for_tree(&lane).unwrap().prompt_tokens, 11);
        assert_eq!(store.usage_for_tree(&leaf).unwrap().prompt_tokens, 1);

        // Priced per model: a lane on a cheaper role model is its own row.
        store
            .record_model_usage_detailed(
                "tiny",
                "oxen_cloud",
                40,
                4,
                &UsageDetail {
                    session_id: &lane,
                    kind: "turn",
                    cached_prompt_tokens: 30,
                    cache_write_tokens: 8,
                    ..Default::default()
                },
            )
            .unwrap();
        let by_model = store.usage_for_tree_by_model(&root).unwrap();
        let find = |m: &str| by_model.iter().find(|u| u.model == m).unwrap();
        assert_eq!(find("m").prompt_tokens, 111);
        assert_eq!(find("tiny").prompt_tokens, 40);
        // Cache hits ride along, so the hit share can bill at its own rate.
        assert_eq!(find("tiny").cached_prompt_tokens, 30);
        assert_eq!(find("m").cached_prompt_tokens, 0);
        // So do cache writes, which bill at a premium.
        assert_eq!(find("tiny").cache_write_tokens, 8);
        assert_eq!(find("m").cache_write_tokens, 0);
        let all = store.model_usage_breakdown().unwrap();
        assert_eq!(
            all.iter()
                .find(|u| u.model == "tiny")
                .unwrap()
                .cached_prompt_tokens,
            30
        );
        assert_eq!(by_model.len(), 2);
    }

    #[test]
    fn a_sessions_tree_lists_every_lane_with_its_workspace() {
        let store = store();
        let root = store
            .create_session(&SessionMeta {
                workspace: "/proj".into(),
                ..Default::default()
            })
            .unwrap();
        let lane = store
            .create_session(&SessionMeta {
                workspace: "/proj/worktree".into(),
                parent_session: root.clone(),
                ..Default::default()
            })
            .unwrap();
        let leaf = store
            .create_session(&SessionMeta {
                workspace: "/proj".into(),
                parent_session: lane.clone(),
                ..Default::default()
            })
            .unwrap();
        store.create_session(&SessionMeta::default()).unwrap();

        let tree = store.session_tree(&root).unwrap();
        let ids: Vec<&str> = tree.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids.len(), 3);
        for id in [&root, &lane, &leaf] {
            assert!(ids.contains(&id.as_str()), "{id} missing from {ids:?}");
        }
        let lane_member = tree.iter().find(|m| m.id == lane).unwrap();
        assert_eq!(lane_member.workspace, "/proj/worktree");
        assert!(store.session_tree("no-such-session").unwrap().is_empty());
    }

    #[test]
    fn detailed_usage_records_attribution_and_cache_split() {
        let store = store();
        store
            .record_model_usage_detailed(
                "claude-opus-4-8",
                "oxen_cloud",
                10_000,
                300,
                &UsageDetail {
                    session_id: "sess-1",
                    kind: "turn",
                    cached_prompt_tokens: 9_000,
                    cache_write_tokens: 800,
                    latency_ms: Some(2_450),
                    retries: 1,
                    ..Default::default()
                },
            )
            .unwrap();
        // A second call with no cache activity still sums into the totals.
        store
            .record_model_usage_detailed(
                "claude-opus-4-8",
                "oxen_cloud",
                500,
                50,
                &UsageDetail {
                    session_id: "sess-1",
                    kind: "summary",
                    ..Default::default()
                },
            )
            .unwrap();

        let totals = store.cache_usage_totals().unwrap();
        assert_eq!(totals.prompt_tokens, 10_500);
        assert_eq!(totals.cached_prompt_tokens, 9_000);
        assert_eq!(totals.cache_write_tokens, 800);

        // The raw row carries the attribution columns.
        let (session, kind, latency, retries): (String, String, i64, i64) = {
            let conn = store.lock().unwrap();
            conn.query_row(
                "SELECT session_id, kind, latency_ms, retries
                 FROM usage_events WHERE kind = 'turn'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap()
        };
        assert_eq!(session, "sess-1");
        assert_eq!(kind, "turn");
        assert_eq!(latency, 2_450);
        assert_eq!(retries, 1);
    }

    #[test]
    fn m8_migrates_a_pre_detail_ledger_in_place() {
        // A database created before M8 (rows without attribution columns) must
        // open cleanly and report zero cache activity for its legacy rows.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.sqlite");
        {
            let store = HistoryStore::open(&path).unwrap();
            store
                .record_model_usage("legacy-model", "oxen_cloud", 100, 10)
                .unwrap();
        }
        let reopened = HistoryStore::open(&path).unwrap();
        let totals = reopened.cache_usage_totals().unwrap();
        assert_eq!(totals.prompt_tokens, 100);
        assert_eq!(totals.cached_prompt_tokens, 0);
        assert_eq!(totals.cache_write_tokens, 0);
    }

    #[test]
    fn model_usage_persists_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.sqlite");
        {
            let store = HistoryStore::open(&path).unwrap();
            store
                .record_model_usage("m", "oxen_cloud", 100, 50)
                .unwrap();
        }
        let reopened = HistoryStore::open(&path).unwrap();
        assert_eq!(reopened.total_model_tokens().unwrap(), 150);
    }

    #[test]
    fn daily_usage_and_day_breakdown_follow_local_calendar_dates() {
        let store = store();
        // 2025-06-15 12:00:00 UTC stays near June 15 in every practical local
        // timezone; derive SQLite's exact local date so the test pins the same
        // conversion used by production queries.
        let timestamp = 1_750_003_200_i64;
        store
            .record_model_usage_at(
                "model-a",
                "oxen_cloud",
                100,
                25,
                &UsageDetail::default(),
                timestamp,
            )
            .unwrap();
        store
            .record_model_usage_at(
                "model-b",
                "unpriced",
                50,
                10,
                &UsageDetail::default(),
                timestamp,
            )
            .unwrap();
        let (date, year): (String, i32) = {
            let conn = store.lock().unwrap();
            conn.query_row(
                "SELECT date(?1, 'unixepoch', 'localtime'),
                        CAST(strftime('%Y', ?1, 'unixepoch', 'localtime') AS INTEGER)",
                [timestamp],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
        };

        let days = store.daily_usage(year).unwrap();
        assert_eq!(days.len(), 1);
        assert_eq!(days[0].date, date);
        assert_eq!(days[0].prompt_tokens, 150);
        assert_eq!(days[0].completion_tokens, 35);

        let rows = store.model_usage_for_day(&date).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].model, "model-a");
        assert_eq!(rows[0].prompt_tokens, 100);
    }

    #[test]
    fn a_fork_copies_the_transcript_up_to_the_cut_and_remembers_its_source() {
        let store = store();
        let src = store
            .create_session(&SessionMeta {
                workspace: "/w".into(),
                model: "m".into(),
                ..Default::default()
            })
            .unwrap();
        for (role, text) in [
            ("user", "first"),
            ("assistant", "a1"),
            ("user", "second"),
            ("assistant", "a2"),
        ] {
            store
                .append_message(&src, &serde_json::json!({"role": role, "content": text}))
                .unwrap();
        }
        store
            .save_session_state(&src, RULE_HISTORY_STATE, &serde_json::json!({"x": 1}))
            .unwrap();
        store
            .save_session_state(&src, FINISHED_STATE, &serde_json::json!({"tied": true}))
            .unwrap();
        // Rewind to before "second": keep seq 0..=1.
        let fork = store.fork_session(&src, Some(1)).unwrap();
        let kept = store.messages(&fork).unwrap();
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[1]["content"], "a1");
        assert_eq!(store.messages(&src).unwrap().len(), 4, "source untouched");
        assert_eq!(
            store.forked_from(&fork).unwrap(),
            Some((src.clone(), Some(1)))
        );
        assert_eq!(store.forked_from(&src).unwrap(), None);
        // Appending continues the numbering from the cut.
        let seq = store
            .append_message(
                &fork,
                &serde_json::json!({"role": "user", "content": "third"}),
            )
            .unwrap();
        assert_eq!(seq, 2);
        // A cut fork leaves transcript projections behind (the rule history
        // as of "now" would count reminders the fork never saw); everything
        // else rides along. A plain copy keeps them all.
        let state: Option<serde_json::Value> =
            store.session_state(&fork, RULE_HISTORY_STATE).unwrap();
        assert_eq!(state, None, "projections are not copied across a cut");
        let finished: Option<serde_json::Value> =
            store.session_state(&fork, FINISHED_STATE).unwrap();
        assert_eq!(finished, Some(serde_json::json!({"tied": true})));
        let copy = store.fork_session(&src, None).unwrap();
        let state: Option<serde_json::Value> =
            store.session_state(&copy, RULE_HISTORY_STATE).unwrap();
        assert_eq!(state, Some(serde_json::json!({"x": 1})));
        assert_eq!(
            store.user_turns(&src).unwrap(),
            vec![(0, "first".to_string()), (2, "second".to_string())]
        );
        assert!(store.fork_session("nope", None).is_err());
    }

    #[test]
    fn synthetic_user_rows_reach_the_transcript_but_are_not_rewind_points() {
        let store = store();
        let id = store.create_session(&meta()).unwrap();
        store
            .append_message(&id, &serde_json::json!({"role": "user", "content": "look"}))
            .unwrap();
        store
            .append_message(
                &id,
                &serde_json::json!({"role": "assistant", "tool_calls": [{"id": "c1",
                    "type": "function", "function": {"name": "preview_screenshot", "arguments": "{}"}}]}),
            )
            .unwrap();
        store
            .append_message(
                &id,
                &serde_json::json!({"role": "tool", "tool_call_id": "c1", "content": "ok"}),
            )
            .unwrap();
        let stub = serde_json::json!({"role": "user", "content": "The image(s) produced by the tool call above:"});
        let seq = store
            .append_raw_synthetic_message(&id, "user", Some("The image(s)…"), &stub.to_string())
            .unwrap();
        assert_eq!(seq, 3);
        store
            .append_message(
                &id,
                &serde_json::json!({"role": "assistant", "content": "a red button"}),
            )
            .unwrap();
        store
            .append_message(
                &id,
                &serde_json::json!({"role": "user", "content": "thanks"}),
            )
            .unwrap();
        // The model still sees the stub in order …
        let all = store.messages(&id).unwrap();
        assert_eq!(all.len(), 6);
        assert_eq!(
            all[3]["content"],
            "The image(s) produced by the tool call above:"
        );
        // … but a rewind is only offered the two messages the user typed.
        assert_eq!(
            store.user_turns(&id).unwrap(),
            vec![(0, "look".to_string()), (5, "thanks".to_string())]
        );
        // The flag survives a fork.
        let fork = store.fork_session(&id, Some(4)).unwrap();
        assert_eq!(
            store.user_turns(&fork).unwrap(),
            vec![(0, "look".to_string())]
        );
    }

    #[test]
    fn a_rewind_cut_never_leaves_a_fork_mid_tool_round() {
        let store = store();
        let id = store.create_session(&meta()).unwrap();
        let call = serde_json::json!({"role": "assistant", "tool_calls": [{"id": "c1",
            "type": "function", "function": {"name": "read_file", "arguments": "{}"}}]});
        for m in [
            serde_json::json!({"role": "system", "content": "sys"}), // 0
            serde_json::json!({"role": "user", "content": "first"}), // 1
            serde_json::json!({"role": "assistant", "content": "a1"}), // 2
            serde_json::json!({"role": "user", "content": "second"}), // 3
            call.clone(),                                            // 4
            serde_json::json!({"role": "tool", "tool_call_id": "c1", "content": "…"}), // 5
            serde_json::json!({"role": "user", "content": "wait, stop"}), // 6 (interjection)
            serde_json::json!({"role": "assistant", "content": "a2"}), // 7
            serde_json::json!({"role": "user", "content": "third"}), // 8
            call,                                                    // 9 (turn interrupted)
            serde_json::json!({"role": "user", "content": "fourth"}), // 10
        ] {
            store.append_message(&id, &m).unwrap();
        }
        // The plain case: the row before the turn is a finished reply.
        assert_eq!(store.rewind_cut(&id, 3).unwrap(), 2);
        assert_eq!(store.rewind_cut(&id, 8).unwrap(), 7);
        // Before the interjection the transcript ends on tool results; the
        // cut backs up to the reply that opened the round.
        assert_eq!(store.rewind_cut(&id, 6).unwrap(), 3);
        // Before "fourth" sits an unanswered tool call.
        assert_eq!(store.rewind_cut(&id, 10).unwrap(), 8);
        // The very first message: nothing but the system prompt survives.
        assert_eq!(store.rewind_cut(&id, 1).unwrap(), 0);
        let empty = store.create_session(&meta()).unwrap();
        store
            .append_message(
                &empty,
                &serde_json::json!({"role": "user", "content": "only"}),
            )
            .unwrap();
        assert_eq!(store.rewind_cut(&empty, 0).unwrap(), -1);
    }

    #[test]
    fn child_sessions_say_what_was_asked_and_where_they_got_to() {
        let store = HistoryStore::open_in_memory().unwrap();
        let parent = store.create_session(&SessionMeta::default()).unwrap();
        let child = SessionMeta {
            parent_session: parent.clone(),
            ..SessionMeta::default()
        };
        let child = store.create_session(&child).unwrap();
        let say = |role: &str, text: &str| {
            let message = serde_json::json!({"role": role, "content": text});
            store.append_message(&child, &message).unwrap();
        };
        say("system", "rules");
        say("user", "look around");
        say("assistant", "nothing here");
        let children = store.child_sessions(&parent).unwrap();
        assert_eq!(children.len(), 1);
        assert_eq!(
            (children[0].id.as_str(), children[0].messages),
            (child.as_str(), 3)
        );
        let text = |m: &Option<serde_json::Value>| m.as_ref().unwrap()["content"].clone();
        assert_eq!(text(&children[0].first_prompt), "look around");
        assert_eq!(text(&children[0].last_message), "nothing here");
    }

    #[test]
    fn stored_messages_come_with_who_wrote_them() {
        let store = HistoryStore::open_in_memory().unwrap();
        let session = store.create_session(&SessionMeta::default()).unwrap();
        for (text, synthetic) in [("typed", false), ("a reminder", true)] {
            let raw = serde_json::json!({"role": "user", "content": text}).to_string();
            if synthetic {
                store
                    .append_raw_synthetic_message(&session, "user", None, &raw)
                    .unwrap();
            } else {
                store
                    .append_raw_message(&session, "user", None, &raw)
                    .unwrap();
            }
        }
        let all = store.stored_messages_after(&session, -1).unwrap();
        let authors: Vec<_> = all.iter().map(|m| (m.seq, m.synthetic)).collect();
        assert_eq!(authors, [(0, false), (1, true)]);
        assert_eq!(store.stored_messages_after(&session, 0).unwrap(), all[1..]);
    }

    #[test]
    fn lanes_live_under_their_parent_and_out_of_every_chat_list() {
        let store = HistoryStore::open_in_memory().unwrap();
        let parent = store.create_session(&meta()).unwrap();
        let lane = store
            .create_session(&SessionMeta {
                parent_session: parent.clone(),
                ..meta()
            })
            .unwrap();
        for id in [&parent, &lane] {
            store
                .append_message(id, &serde_json::json!({"role": "user", "content": "hello"}))
                .unwrap();
            store
                .append_message(
                    id,
                    &serde_json::json!({"role": "assistant", "content": "reply"}),
                )
                .unwrap();
        }
        assert_eq!(store.session_meta(&lane).unwrap().parent_session, parent);

        // Chat listings, the thread overview, and project counts all skip the lane.
        let listed: Vec<String> = store
            .list_sessions()
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(listed, vec![parent.clone()]);
        let board: Vec<String> = store
            .thread_rows()
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(board, vec![parent.clone()]);
        assert_eq!(
            store
                .session_counts_by_workspace()
                .unwrap()
                .get(&meta().workspace),
            Some(&1)
        );

        // The lane is reachable through its parent, record-less until it ends.
        let lanes = store.lanes_of(&parent).unwrap();
        assert_eq!(lanes.len(), 1);
        assert_eq!(lanes[0].id, lane);
        assert!(lanes[0].record.is_none());
        store
            .save_session_state(&lane, LANE_STATE, &serde_json::json!({"label": "scan"}))
            .unwrap();
        assert_eq!(
            store.lanes_of(&parent).unwrap()[0].record.as_ref().unwrap()["label"],
            "scan"
        );
        assert_eq!(
            store.last_assistant_text(&lane).unwrap().as_deref(),
            Some("reply")
        );

        // Deleting the parent takes the lane with it.
        store.delete_session(&parent).unwrap();
        assert!(store.session_meta(&lane).is_err());
        assert!(store.messages(&lane).unwrap().is_empty());
    }

    #[test]
    fn migrations_are_valid_and_reach_latest_version() {
        // rusqlite_migration checks the chain round-trips and the final
        // user_version matches the migration count.
        assert!(migrations().validate().is_ok());
        let store = store();
        let conn = store.lock().unwrap();
        let user_version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(user_version, 17);
    }

    #[test]
    fn released_migrations_are_frozen() {
        use sha2::{Digest, Sha256};

        // The schema after each step. Only ever append to this list: a changed
        // entry means databases already past that step would miss the change.
        const RELEASED: &[&str] = &[
            "bf6a96baf86e",
            "57b6e29ca93c",
            "0fc029fbc97c",
            "61ba58713f94",
            "e3dd219a3ecc",
            "e3dd219a3ecc",
            "308df896d0b5",
            "b01eca7c4c9d",
            "5e2956334211",
            "4650c385d062",
            "ef178ac99fc6",
            "270ea5474688",
            "c1631a05cf9a",
            "386e403e597c",
            "a5490d0a923b",
            "82e7104e71fc",
            "02f67b473a6d",
        ];
        let mut conn = Connection::open_in_memory().unwrap();
        let mut actual = Vec::new();
        for version in 1..=RELEASED.len() {
            migrations().to_version(&mut conn, version).unwrap();
            let mut hash = Sha256::new();
            let mut query = conn
                .prepare("SELECT name, COALESCE(sql, '') FROM sqlite_master ORDER BY name")
                .unwrap();
            let mut rows = query.query([]).unwrap();
            while let Some(row) = rows.next().unwrap() {
                hash.update(row.get::<_, String>(0).unwrap());
                hash.update(row.get::<_, String>(1).unwrap());
            }
            actual.push(format!("{:x}", hash.finalize())[..12].to_string());
        }
        assert_eq!(actual, RELEASED);
    }

    #[test]
    fn front_ends_upgrading_a_history_together_all_succeed() {
        for from in [0, 13] {
            for _ in 0..2 {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("history.sqlite");
                // The race is over the version, not durability, so skip the
                // disk syncs that would make up nearly all of this test.
                let open = || {
                    let conn = Connection::open(&path).unwrap();
                    conn.busy_timeout(std::time::Duration::from_secs(5))
                        .unwrap();
                    conn.pragma_update(None, "synchronous", "OFF").unwrap();
                    conn
                };
                migrations().to_version(&mut open(), from).unwrap();
                let start = std::sync::Barrier::new(3);
                std::thread::scope(|scope| {
                    for _ in 0..3 {
                        scope.spawn(|| {
                            let mut conn = open();
                            start.wait();
                            migrate(&mut conn).unwrap();
                        });
                    }
                });
            }
        }
    }

    #[test]
    fn a_history_from_a_newer_version_asks_for_an_update_and_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.sqlite");
        drop(HistoryStore::open(&path).unwrap());
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", 9999).unwrap();

        let error = HistoryStore::open(&path).err().unwrap();
        assert!(matches!(error, HistoryError::NewerSchema), "{error}");
        assert!(error.to_string().contains("Update both"), "{error}");
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 9999);
    }

    #[test]
    fn v15_usage_survives_upgrade_and_reopening_a_combo_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.sqlite");
        {
            let mut conn = Connection::open(&path).unwrap();
            migrations().to_version(&mut conn, 15).unwrap();
            conn.execute_batch(
                "INSERT INTO usage_events (model, source, prompt_tokens, completion_tokens, created_at)
                 VALUES ('model', 'cli', 7, 3, 1);",
            )
            .unwrap();
        }
        {
            let store = HistoryStore::open(&path).unwrap();
            store.lock().unwrap().execute_batch(
                "INSERT INTO usage_events (model, source, prompt_tokens, completion_tokens, created_at, stage, cost_nanos)
                 VALUES ('model', 'cli', 5, 4, 2, 'plan', 123);",
            ).unwrap();
        }
        let store = HistoryStore::open(&path).unwrap();
        store.record_model_usage("model", "cli", 2, 1).unwrap();
        let conn = store.lock().unwrap();
        let mut query = conn
            .prepare("SELECT prompt_tokens, stage, cost_nanos FROM usage_events ORDER BY id")
            .unwrap();
        let rows = query
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            rows,
            [
                (7, String::new(), None),
                (5, "plan".into(), Some(123)),
                (2, String::new(), None)
            ]
        );
    }

    #[test]
    fn chats_and_usage_from_before_the_combo_rename_keep_theirs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.sqlite");
        {
            let mut conn = Connection::open(&path).unwrap();
            migrations().to_version(&mut conn, 16).unwrap();
            conn.execute_batch(
                r#"INSERT INTO sessions (id, workspace, model, created_at) VALUES ('s', '/w', 'm', 1);
                 INSERT INTO session_state (session_id, key, raw_json)
                 VALUES ('s', 'lineup', '{"lineup":{"name":"frugal","auto":true},"stage":"fix"}');
                 INSERT INTO usage_events (model, source, prompt_tokens, completion_tokens, created_at, lineup, stage)
                 VALUES ('m', 'cli', 7, 3, 1, 'frugal', 'plan');"#,
            )
            .unwrap();
        }
        let store = HistoryStore::open(&path).unwrap();
        let state: serde_json::Value = store.session_state("s", COMBO_STATE).unwrap().unwrap();
        assert_eq!(
            state,
            serde_json::json!({"combo": {"name": "frugal", "auto": true}, "stage": "fix"})
        );
        let calls = store.usage_calls(&crate::UsageFilter::default()).unwrap();
        assert_eq!(calls[0].combo, "frugal");
    }

    #[test]
    fn upgrades_the_released_v5_usage_summary_to_usage_events() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v5-usage.sqlite");

        // The first usage release shipped this aggregate table at user_version
        // 5. Its replacement needs a new migration so existing databases do
        // not report their obsolete version as current and skip the thread overview.
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (
                     id          TEXT PRIMARY KEY,
                     workspace   TEXT NOT NULL,
                     model       TEXT NOT NULL,
                     created_at  INTEGER NOT NULL,
                     provider TEXT NOT NULL DEFAULT '',
                     base_url TEXT NOT NULL DEFAULT '',
                     mode TEXT NOT NULL DEFAULT '',
                     context_window INTEGER,
                     system_prompt_version TEXT NOT NULL DEFAULT '',
                     theme TEXT NOT NULL DEFAULT '',
                     transcript_version INTEGER NOT NULL DEFAULT 1,
                     review_status TEXT NOT NULL DEFAULT ''
                 );
                 CREATE TABLE messages (
                     id          INTEGER PRIMARY KEY AUTOINCREMENT,
                     session_id  TEXT NOT NULL REFERENCES sessions(id),
                     seq         INTEGER NOT NULL,
                     role        TEXT NOT NULL,
                     content     TEXT,
                     raw_json    TEXT NOT NULL,
                     created_at  INTEGER NOT NULL
                 );
                 CREATE UNIQUE INDEX idx_messages_session_seq ON messages(session_id, seq);
                 CREATE TABLE model_usage (
                     model             TEXT PRIMARY KEY,
                     prompt_tokens     INTEGER NOT NULL DEFAULT 0,
                     completion_tokens INTEGER NOT NULL DEFAULT 0,
                     cost_micros       INTEGER NOT NULL DEFAULT 0,
                     updated_at        INTEGER NOT NULL
                 );
                 INSERT INTO model_usage
                     (model, prompt_tokens, completion_tokens, cost_micros, updated_at)
                 VALUES ('claude-opus-4-8', 1200, 300, 42, 1_700_000_000);
                 PRAGMA user_version = 5;",
            )
            .unwrap();
        }

        let store = HistoryStore::open(&path).unwrap();
        let usage = store.model_usage_breakdown().unwrap();
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0].model, "claude-opus-4-8");
        assert_eq!(usage[0].source, "unpriced");
        assert_eq!(usage[0].prompt_tokens, 1200);
        assert_eq!(usage[0].completion_tokens, 300);
        // Rows written before the synthetic flag existed count as typed.
        let id = store.create_session(&meta()).unwrap();
        store
            .append_message(&id, &serde_json::json!({"role": "user", "content": "old"}))
            .unwrap();
        assert_eq!(store.user_turns(&id).unwrap(), vec![(0, "old".to_string())]);
    }

    #[test]
    fn review_status_defaults_empty_and_updates() {
        let store = store();
        let session = store.create_session(&meta()).unwrap();
        store
            .append_message(&session, &Message::user("hi"))
            .unwrap();

        // Unreviewed by default.
        assert_eq!(store.list_sessions().unwrap()[0].review_status, "");

        store.set_review_status(&session, "kept").unwrap();
        assert_eq!(store.list_sessions().unwrap()[0].review_status, "kept");
        assert_eq!(store.review_status(&session).unwrap(), "kept");
        assert!(matches!(
            store.review_status("nope").unwrap_err(),
            HistoryError::SessionNotFound(_)
        ));

        store.set_review_status(&session, "rejected").unwrap();
        assert_eq!(store.list_sessions().unwrap()[0].review_status, "rejected");

        // Unknown session errors.
        assert!(matches!(
            store.set_review_status("nope", "kept").unwrap_err(),
            HistoryError::SessionNotFound(_)
        ));
    }

    #[test]
    fn set_review_status_many_updates_all_and_reports_count() {
        let store = store();
        let a = store.create_session(&meta()).unwrap();
        let b = store.create_session(&meta()).unwrap();
        store.append_message(&a, &Message::user("a")).unwrap();
        store.append_message(&b, &Message::user("b")).unwrap();

        let changed = store
            .set_review_status_many(&[a.clone(), b.clone(), "missing".into()], "kept")
            .unwrap();
        // Two real sessions updated; the missing id changes nothing.
        assert_eq!(changed, 2);
        let sessions = store.list_sessions().unwrap();
        assert!(sessions.iter().all(|s| s.review_status == "kept"));
    }

    #[test]
    fn opens_and_upgrades_a_pre_versioning_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.sqlite");

        // Reproduce a database written by the original (pre-migration) code:
        // the M1 tables, user_version left at 0, and a real row of data.
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (
                     id TEXT PRIMARY KEY, workspace TEXT NOT NULL,
                     model TEXT NOT NULL, created_at INTEGER NOT NULL);
                 CREATE TABLE messages (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     session_id TEXT NOT NULL REFERENCES sessions(id),
                     seq INTEGER NOT NULL, role TEXT NOT NULL,
                     content TEXT, raw_json TEXT NOT NULL,
                     created_at INTEGER NOT NULL);
                 INSERT INTO sessions (id, workspace, model, created_at)
                     VALUES ('s1', '/tmp/p', 'claude-opus-4-8', 1);
                 INSERT INTO messages (session_id, seq, role, content, raw_json, created_at)
                     VALUES ('s1', 0, 'user', 'hi', '{\"role\":\"user\",\"content\":\"hi\"}', 1);",
            )
            .unwrap();
        }

        // Opening runs the migrations: data survives and the new metadata columns
        // exist (defaulted), so an old session resumes without ambiguity.
        let store = HistoryStore::open(&path).unwrap();
        let msgs = store.messages("s1").unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["content"], "hi");

        let loaded = store.session_meta("s1").unwrap();
        assert_eq!(loaded.model, "claude-opus-4-8");
        assert_eq!(loaded.provider, ""); // defaulted by the migration
        assert_eq!(loaded.context_window, None);
    }

    #[test]
    fn records_and_reads_back_rich_session_metadata() {
        let store = store();
        let id = store
            .create_session(&SessionMeta {
                workspace: "/tmp/p".into(),
                model: "qwen3".into(),
                provider: "oxen".into(),
                base_url: "http://localhost:8080/api/ai".into(),
                mode: "local".into(),
                context_window: Some(32_000),
                parent_session: String::new(),
                system_prompt_version: "v3".into(),
                theme: "oregon".into(),
            })
            .unwrap();

        let got = store.session_meta(&id).unwrap();
        assert_eq!(got.mode, "local");
        assert_eq!(got.base_url, "http://localhost:8080/api/ai");
        assert_eq!(got.context_window, Some(32_000));
        assert_eq!(got.theme, "oregon");
    }

    #[test]
    fn multimodal_user_message_titles_by_its_text_part() {
        let store = store();
        let session = store.create_session(&meta()).unwrap();
        // A user message with an attachment serializes content as an array of
        // parts. The title must come from the text part, not be NULL.
        let multimodal = serde_json::json!({
            "role": "user",
            "content": [
                { "type": "text", "text": "what's in this screenshot?" },
                { "type": "image_url", "image_url": { "url": "data:image/png;base64,AAAA" } }
            ]
        });
        store.append_message(&session, &multimodal).unwrap();

        let sessions = store.list_sessions().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(
            sessions[0].title.as_deref(),
            Some("what's in this screenshot?")
        );
    }
}
