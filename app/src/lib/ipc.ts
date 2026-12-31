// Typed wrappers over Tauri commands and events. Components import from here —
// never call `invoke`/`listen` directly.

import { invoke } from "@tauri-apps/api/core";
import type { FeatureFlags } from "./features";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open, save } from "@tauri-apps/plugin-dialog";
import type {
  UpdateStatus,
  ApprovalChoice,
  ApprovalEvent,
  ApprovalRequestEvent,
  CatalogModel,
  PermissionMode,
  PermissionRuleKind,
  PermissionScope,
  PermissionsView,
  CloudModel,
  ConnectionView,
  DownloadProgress,
  HardwareProfile,
  HfHit,
  InstalledView,
  LocalStatus,
  ModelRef,
  OxenModelHit,
  RuntimeInstallEvent,
  RuntimeStatus,
  QuestionAnswer,
  QuestionPayload,
  SessionInfo,
  SessionSummary,
  ApprovedPlan,
  Combo,
  ComboEntry,
  ComboStage,
  PlanModeEvent,
  PlanReadyEvent,
  StageChangedEvent,
  UsageReport,
  ImportSourceStatus,
  ImportReport,
  CanvasEvent,
  FsChangedEvent,
  MediaChangedEvent,
  LocalMediaProgressEvent,
  LocalMediaStatus,
  MediaItem,
  MediaDestination,
  MediaModelSummary,
  MediaNamespace,
  MemoryNotice,
  MemoryStatus,
  MediaPrefs,
  GitFileDiff,
  GitFileState,
  ThreadSnapshot,
  OpenFileEvent,
  Project,
  StartProjectInput,
  SessionView,
  StageRun,
  Theme,
  ThemeSummary,
  TokenEvent,
  ToolEvent,
  ToolProgressEvent,
  ToolDeltaEvent,
  ThroughputEvent,
  UsageEvent,
  UsageBreakdown,
  DailyUsageRow,
  CompactedEvent,
  NoticeEvent,
  CompressionEvent,
  CompressionMode,
  PatternCheck,
  RetryEvent,
  RuleSets,
  RuleSpec,
  RuleSuggestion,
  ChatMessage,
  FileBody,
  FileEntry,
  ToolDefinition,
  ToolInfo,
  CustomToolSpec,
  SkillInfo,
  SkillScope,
  CodeReviewConfig,
  ModelRole,
  ModelRoles,
  StudyAnswerRequest,
  StudyAnswerResult,
  StudyBatch,
  StudyBatchRequest,
  StudyProfile,
  CodeReviewProgressEvent,
  CodeReviewRunResult,
  CodeReviewTokenEvent,
  CodeReviewToolEvent,
  FleetActivityEvent,
  FleetBudgetEvent,
  FleetAgentEvent,
  FleetStartedEvent,
  PreviewBounds,
  PreviewConsoleEvent,
  PreviewEvent,
  PreviewPrefs,
  PreviewStatus,
  AgentSummary,
  TasksChangedEvent,
  TaskSummary,
  ProjectOpenEvent,
  TurnEndedEvent,
  RewindFileChange,
  RewindOutcome,
  RewindPlan,
  RewindPoint,
} from "./types";

// ---- session / agent -------------------------------------------------------

export const sessionInfo = () => invoke<SessionInfo>("session_info");
export const listSessions = () => invoke<SessionSummary[]>("list_sessions");
/** Every subagent lane of a chat, running and finished (the agents hub). */
export const listAgents = (session: string) =>
  invoke<AgentSummary[]>("list_agents", { session });
/** Hand a running lane a message for its next round. Resolves false once
 *  the lane has ended. */
export const interjectAgent = (session: string, lane: string, text: string) =>
  invoke<boolean>("interject_agent", { session, lane, text });
/** Hand a chat's running turn a message for its next step (between model
 *  rounds) instead of holding it until the turn ends. Resolves false when no
 *  turn is running. Delivery is announced by `onInterjected`. */
export const interject = (session: string, text: string) =>
  invoke<boolean>("interject", { session, text });
/** Take back every `interject`ed message the turn has not delivered yet. */
export const retractInterjections = (session: string) =>
  invoke<string[]>("retract_interjections", { session });
/** A chat's background shell tasks, running and ended. */
export const listTasks = (session: string) => invoke<TaskSummary[]>("list_tasks", { session });
/** Kill one background task (its whole process group). */
export const killBackgroundTask = (session: string, id: number) =>
  invoke<string>("kill_background_task", { session, id });
/** All-time total tokens used across every stored session (a running grand total). */
export const totalTokensUsed = () => invoke<number>("total_tokens_used");
/** Estimated all-time Oxen cloud spend from recorded per-model usage and the
 *  current catalog rates. `null` when pricing cannot be resolved. */
export const totalCostUsd = () => invoke<number | null>("total_cost_usd");
/** The per-model usage breakdown (most-spent first) plus the grand total, for
 *  the Usage settings page. */
export const modelUsageBreakdown = (date: string | null = null) =>
  invoke<UsageBreakdown>("model_usage_breakdown", { date });
/** What a chat has spent so far, subagents included, priced per model. */
export const sessionTreeUsage = (session: string) =>
  invoke<UsageBreakdown>("session_tree_usage", { session });
/** Daily input/output totals for a local-calendar year, for the activity grid. */
export const dailyUsage = (year: number) => invoke<DailyUsageRow[]>("daily_usage", { year });
/** A session's raw persisted transcript (verbatim, read-only) for the dev inspector. */
export const sessionMessages = (id: string) => invoke<ChatMessage[]>("session_messages", { id });
/** Which combo stage and model did each stretch of that transcript. */
export const sessionStages = (id: string) => invoke<StageRun[]>("session_stages", { id });
/** The tool definitions (JSON schemas) the current agent advertises to the model. */
export const toolDefinitions = () => invoke<ToolDefinition[]>("tool_definitions");

// ---- tools (manage which tools the agent may call) -------------------------

/** Every tool (built-in + custom) with its enabled/override state, for the Tools page. */
export const listTools = () => invoke<ToolInfo[]>("list_tools");
/** Add a new custom HTTP tool, or update the one with the same name. */
export const addCustomTool = (spec: CustomToolSpec) => invoke<void>("add_custom_tool", { spec });
/** Remove a custom tool (built-ins can only be disabled). */
export const removeCustomTool = (name: string) => invoke<void>("remove_custom_tool", { name });

// ---- reviewed project memories ------

export type MemoryTarget = { workspace: string; session: string | null };
export type ProjectNote = {
  revision: string;
  source: string;
  title: string;
  body: string;
  update: boolean;
  dismissed: boolean;
  changes?: string | null;
};
export type MemoryMode = "off" | "manual" | "auto" | "assisted";
export type MemoryChange =
  | { action: "add"; body: string; personal: boolean }
  | { action: "undo"; revision: string }
  | { action: "mode"; mode: MemoryMode };
export type MemoryInbox = { available: ProjectNote[]; saved: ProjectNote[]; warnings: string[]; mode?: MemoryMode; undo?: string | null };
export const manageMemory = (target: MemoryTarget, change: MemoryChange) =>
  invoke<string>("manage_memory", { target, change });

export const memoryInbox = (target: MemoryTarget, preview: boolean) =>
  invoke<MemoryInbox>("memory_inbox", { target, preview });
export const reviewMemories = (target: MemoryTarget, selected: string[], seen: string[], forget: string[], edits: Record<string,string> = {}) =>
  invoke<void>("review_memories", { target, selected, seen, forget, edits });

export type MemoryAdvice = {
  note: number;
  kind: string;
  reason: string;
  related?: number | null;
  replacement?: string | null;
};
export const memoryDestination = (target: MemoryTarget) => invoke<string>("memory_destination", { target });
export const adviseMemories = (target: MemoryTarget, destination: string, notes: Pick<ProjectNote, "title" | "body">[]) =>
  invoke<MemoryAdvice[]>("advise_memories", { target, destination, notes });
export const onMemoriesUsed = (handler: (e: { session: string; revisions: string[] }) => void) =>
  listen<{ session: string; revisions: string[] }>("agent://memories-used", (e) => handler(e.payload));

// ---- skills (reusable SKILL.md instructions the model loads on demand) ------

/** Every skill visible from the active project, for the Skills page. */
export const listSkills = () => invoke<SkillInfo[]>("list_skills");
/** Start a new, empty draft skill; fails if one by that name already exists. */
export const createSkill = (scope: SkillScope, name: string) =>
  invoke<void>("create_skill", { scope, name });
/** Rename a skill and/or move it between scopes (supporting files included). */
export const renameSkill = (
  fromScope: SkillScope,
  fromName: string,
  toScope: SkillScope,
  toName: string,
) => invoke<void>("rename_skill", { fromScope, fromName, toScope, toName });
/** Create a skill, or update the one with the same name + scope. Empty
 *  description/instructions save a draft. */
export const saveSkill = (scope: SkillScope, name: string, description: string, instructions: string) =>
  invoke<void>("save_skill", { scope, name, description, instructions });
/** Write a skill's folder to `path` as a zip, laid out the way claude.ai's
 *  "Upload skill" expects (`<name>/SKILL.md`). */
export const exportSkill = (scope: SkillScope, name: string, path: string) =>
  invoke<void>("export_skill", { scope, name, path });
/** Import a skill from a `.zip`, `.skill`, or `SKILL.md`; resolves with its name. */
export const importSkill = (scope: SkillScope, path: string) =>
  invoke<string>("import_skill", { scope, path });

/** Native "save as" for a skill export. Null if cancelled. */
export async function pickSkillExportPath(name: string): Promise<string | null> {
  const chosen = await save({
    title: "Export skill",
    defaultPath: `${name}.zip`,
    filters: [{ name: "Skill archive", extensions: ["zip"] }],
  });
  return chosen ?? null;
}

/** Native file picker for a skill to import. Null if cancelled. */
export async function pickSkillFile(): Promise<string | null> {
  const selected = await open({
    multiple: false,
    title: "Import a skill",
    filters: [{ name: "Skill", extensions: ["zip", "skill", "md"] }],
  });
  return typeof selected === "string" ? selected : null;
}
/** Delete a skill's directory (SKILL.md plus supporting files). */
export const deleteSkill = (scope: SkillScope, name: string) =>
  invoke<void>("delete_skill", { scope, name });
/** Enable or disable a skill (applies to new/resumed chats). */
export const setSkillEnabled = (name: string, enabled: boolean) =>
  invoke<void>("set_skill_enabled", { name, enabled });
/** Enable or disable a built-in tool (applies to new/resumed chats). */
export const setToolEnabled = (name: string, enabled: boolean) =>
  invoke<void>("set_tool_enabled", { name, enabled });
/** Override (or clear, with null) the description the model sees for a tool. */
export const setToolDescription = (name: string, description: string | null) =>
  invoke<void>("set_tool_description", { name, description });

// ---- desktop UI preferences (~/.oxen-harness/ui.json) -----------------------

/** The saved UI preferences object, or null on first run. Loaded once at boot
 *  by `lib/uiState.ts` — components read through that cache, not this call. */
export const loadUiState = () => invoke<Record<string, unknown> | null>("load_ui_state");
/** The host's startup flags, shared with native and agent entry points. */
export const loadFeatureFlags = () => invoke<FeatureFlags>("feature_flags");
/** Persist the full UI preferences object (always the whole state). */
export const saveUiState = (state: Record<string, unknown>) =>
  invoke<void>("save_ui_state", { state });

// ---- context compression (shrink stale tool output on the wire) -------------

/** The persisted context-compression mode ("off" | "audit" | "on"). */
export const getCompressionMode = () => invoke<CompressionMode>("get_compression_mode");
/** Set the context-compression mode: persisted for new chats and applied to
 *  the live conversation in place. Returns the refreshed session info. */
export const setCompressionMode = (mode: CompressionMode) =>
  invoke<SessionInfo>("set_compression_mode", { mode });
/** All-time tokens compression saved (or, in audit mode, would have saved). */
export const totalTokensSaved = () => invoke<number>("total_tokens_saved");

// ---- logs / fine-tuning export ---------------------------------------------

/** Write the given sessions to `path` as Oxen chat-completions fine-tuning JSONL;
 *  resolves with the number of conversations written. */
export const exportFinetuning = (path: string, sessionIds: string[], includeTools: boolean) =>
  invoke<number>("export_finetuning", { path, sessionIds, includeTools });

/** Open a native "save as" dialog for the export, defaulting to a `.jsonl` name.
 *  Returns the chosen path (or null if cancelled). */
export async function pickExportPath(defaultName = "finetuning.jsonl"): Promise<string | null> {
  const chosen = await save({
    title: "Export fine-tuning data",
    defaultPath: defaultName,
    filters: [{ name: "JSON Lines", extensions: ["jsonl"] }],
  });
  return chosen ?? null;
}
/** Per importable source (Claude Code, Cursor), how many conversations its
 *  local logs hold and how many were already imported. */
export const importSourcesScan = () => invoke<ImportSourceStatus[]>("import_sources_scan");

/** Import every conversation from one source's local logs; rescans dedup by the
 *  source's own conversation id. Resolves with what the pass did. */
export const importExternal = (source: string) =>
  invoke<ImportReport>("import_external", { source });

/** Resolve an attachment reference (an absolute path, or a path relative to a
 *  session's workspace) to its absolute on-disk path — errors if the file is
 *  gone. The caller renders it through the asset protocol (`convertFileSrc`),
 *  so the webview streams the bytes itself: no base64 copy of every image in
 *  the chat is ever built on the Rust side or held in JS heap. */
export const attachmentPath = (path: string, session?: string) =>
  invoke<string>("attachment_path", { path, session });
export const newSession = () => invoke<SessionInfo>("new_session");
export const resumeSession = (id: string) => invoke<SessionView>("resume_session", { id });
/** Permanently delete a chat session and its messages. */
export const deleteSession = (id: string) => invoke<void>("delete_session", { id });

/** Set a chat's training-data review status ("" | "kept" | "rejected"). */
export const setReviewStatus = (id: string, status: string) =>
  invoke<void>("set_review_status", { id, status });

/** Bulk-set the review status for many chats at once; resolves with the count changed. */
export const setReviewStatusMany = (ids: string[], status: string) =>
  invoke<number>("set_review_status_many", { ids, status });

// ---- threads (every chat's standing, across projects) ----------------------

/** Every native thread with its facts, plus the in-flight session ids. */
export const threadsSnapshot = () => invoke<ThreadSnapshot>("threads_snapshot");
/** Mark a thread finished; resolves with the recorded unix time. */
export const sessionFinish = (id: string) => invoke<number>("session_finish", { id });
/** Reopen a finished thread. */
export const sessionReopen = (id: string) => invoke<void>("session_reopen", { id });
/** Record that the user just looked at one thread (opened its chat, or
 *  watched its turn end); returns the new mark. */
export const sessionMarkSeen = (id: string) => invoke<number>("session_mark_seen", { id });
/** Name a chat; a blank name lets it title itself by its first message again. */
export const renameSession = (id: string, title: string) =>
  invoke<void>("rename_session", { id, title });
/** The messages a chat can be rewound to just before, oldest first. */
export const rewindPoints = (id: string) => invoke<RewindPoint[]>("rewind_points", { id });
/** What rewinding to `turnSeq` would do to the project's files. */
export const rewindPlan = (id: string, turnSeq: number) =>
  invoke<RewindPlan>("rewind_plan", { id, turnSeq });
/** Rewind a chat to just before a message, on a fork. */
export const rewindSession = (id: string, turnSeq: number, restoreFiles: boolean) =>
  invoke<RewindOutcome>("rewind_session", { id, turnSeq, restoreFiles });
/** Return the files a rewind restored to how they were before it. */
export const undoRewind = (id: string, undoToken: string) =>
  invoke<RewindFileChange[]>("undo_rewind", { id, undoToken });

// ---- projects (chats grouped by working directory) -------------------------

export const listProjects = () => invoke<Project[]>("list_projects");
/** Add a folder as a project and make it active; new chats root there. */
export const openProject = (path: string) => invoke<Project>("open_project", { path });
/** Fires when a directory arrives from the command line (`oxen-harness ui <dir>`)
 *  while the app is already running — the single-instance guard focused the
 *  window and forwarded the directory; enter that project. */
export const onProjectOpen = (handler: (e: ProjectOpenEvent) => void) =>
  listen<ProjectOpenEvent>("project://open", (e) => handler(e.payload));
/** `oxen-harness ui <dir> --gallery` on a cold start: the surface to open once
 *  the UI is up (`gallery`, `settings:<page>`, `session:<id>`), handed over
 *  exactly once. */
export const takeLaunchSurface = () => invoke<string | null>("take_launch_surface");
/** Switch the active project to an already-known directory. */
export const setActiveProject = (path: string) => invoke<void>("set_active_project", { path });
/** Select a cloud model for future chats without mutating the chat currently on screen. */
export const selectCloudModelForNewChats = (model: string) =>
  invoke<void>("select_cloud_model_for_new_chats", { model });
export const startProject = (input: StartProjectInput) => invoke<Project>("start_project", { ...input });
export const getDefaultProjectLocation = () => invoke<string | null>("get_default_project_location");
export const setDefaultProjectLocation = (path: string) =>
  invoke<string>("set_default_project_location", { path });
export const updateProject = (
  path: string,
  name: string,
  description: string,
  instructions: string,
  remoteRepo: string | null,
) => invoke<Project>("update_project", { path, name, description, instructions, remoteRepo });
export const addProjectContext = (path: string, contextPaths: string[]) =>
  invoke<Project>("add_project_context", { path, contextPaths });
export const removeProjectContext = (path: string, contextPath: string) =>
  invoke<Project>("remove_project_context", { path, contextPath });
/** Forget a project without deleting its files or chat history. */
export const deleteProject = (path: string) => invoke<void>("delete_project", { path });

// ---- workspace files (the Files tree + Editor dock) --------------------------

/** List one directory of a workspace ("" = the root). The tree loads lazily. */
export const fsListDir = (root: string, path: string) =>
  invoke<FileEntry[]>("fs_list_dir", { root, path });

/** Read a text file for the editor (errors on binary; truncates huge files). */
export const fsReadFile = (root: string, path: string) =>
  invoke<FileBody>("fs_read_file", { root, path });

/** Create an empty file or a folder (fails if the path already exists). */
export const fsCreateEntry = (root: string, path: string, isDir: boolean) =>
  invoke<void>("fs_create_entry", { root, path, isDir });

/** Copy a workspace file into the user's Downloads folder (never replacing
 *  one already there); resolves with where it landed. */
export const fsDownload = (root: string, path: string) =>
  invoke<string>("fs_download", { root, path });
/** Save bytes made in the webview (a grabbed video frame) into Downloads as
 *  `name`, or `name-2.ext`, … when taken; resolves with where they landed.
 *  The bytes go over the bridge raw, the name in a header. */
export const fsSaveDownload = (name: string, bytes: Uint8Array) =>
  invoke<string>("fs_save_download", bytes, {
    headers: { "x-file-name": encodeURIComponent(name) },
  });
/** Copy a file dropped from another app into the workspace folder `dir`
 *  ("" = the root) as `name`, or `name-2.ext`, … when taken; resolves with
 *  its workspace-relative path. Bytes go raw, the destination in headers. */
export const fsImportFile = (root: string, dir: string, name: string, bytes: Uint8Array) =>
  invoke<string>("fs_import_file", bytes, {
    headers: {
      "x-root": encodeURIComponent(root),
      "x-dir": encodeURIComponent(dir),
      "x-file-name": encodeURIComponent(name),
    },
  });
/** Rename a file or folder in place (`name` is the new last component);
 *  resolves with its new workspace-relative path. Never replaces an entry. */
export const fsRename = (root: string, path: string, name: string) =>
  invoke<string>("fs_rename", { root, path, name });
/** Copy a file beside itself; resolves with the copy's workspace-relative path. */
export const fsDuplicate = (root: string, path: string) =>
  invoke<string>("fs_duplicate", { root, path });
/** Move a file or folder to the system Trash (recoverable from there). */
export const fsTrash = (root: string, path: string) => invoke<void>("fs_trash", { root, path });
/** Show a workspace entry ("" = the project folder) in Finder / the file manager. */
export const fsReveal = (root: string, path: string) => invoke<void>("fs_reveal", { root, path });
/** The canonical absolute path of a workspace file, symlink-checked against
 *  the workspace boundary — the only path that may be handed to the asset
 *  protocol (`convertFileSrc`). Errors for anything that resolves outside. */
export const fsAssetPath = (root: string, path: string) =>
  invoke<string>("fs_asset_path", { root, path });

/** The workspace's changed files (VS Code Source-Control style), or null when
 *  the workspace isn't a git repository. */
export const gitStatus = (root: string) =>
  invoke<GitFileState[] | null>("git_status", { root });

/** The unified diff for one changed file (working tree vs HEAD; untracked
 *  files read as fully added). */
export const gitDiff = (root: string, path: string) =>
  invoke<GitFileDiff>("git_diff", { root, path });

/** Start native FS watching of a workspace root (idempotent). Changes arrive
 *  as debounced `fs://changed` batches — see {@link onFsChanged}. */
export const fsWatch = (root: string) => invoke<void>("fs_watch", { root });

/** Stop watching a workspace root. */
export const fsUnwatch = (root: string) => invoke<void>("fs_unwatch", { root });

/** Fires when files under a watched workspace change on disk (any process). */
export const onFsChanged = (handler: (e: FsChangedEvent) => void) =>
  listen<FsChangedEvent>("fs://changed", (e) => handler(e.payload));

/** Open a native folder picker, returning the chosen directory (or null). */
export async function pickFolder(): Promise<string | null> {
  const selected = await open({ directory: true, multiple: false, title: "Open a project folder" });
  return typeof selected === "string" ? selected : null;
}

/** Choose a parent directory for a new project folder. */
export async function pickProjectParent(): Promise<string | null> {
  const selected = await open({ directory: true, multiple: false, title: "Choose where to create the project" });
  return typeof selected === "string" ? selected : null;
}

/** Choose durable text, PDF, or image references for a project. */
export async function pickProjectContext(): Promise<string[]> {
  const selected = await open({
    multiple: true,
    title: "Add project context",
    filters: [{
      name: "Project context",
      extensions: [
        "txt", "md", "markdown", "rst", "csv", "tsv", "json", "jsonl", "toml", "yaml", "yml",
        "xml", "html", "css", "js", "jsx", "ts", "tsx", "py", "rs", "go", "java", "kt", "swift",
        "c", "h", "cpp", "hpp", "rb", "php", "sh", "sql", "log", "pdf", "png", "jpg", "jpeg",
        "gif", "webp", "bmp", "tiff", "heic",
      ],
    }],
  });
  if (!selected) return [];
  return Array.isArray(selected) ? selected : [selected];
}

/** Run one user turn in `session`; streams via session-tagged `agent://token` /
 *  `agent://tool` events. Resolves with the assistant's final text. Multiple
 *  sessions can run at once, so a chat keeps going after you switch away.
 *  `attachments` are absolute file paths of dropped images/PDFs to send along. */
export const runTurn = (session: string, prompt: string, attachments: string[] = []) =>
  invoke<string>("run_turn", { session, prompt, attachments });

/** Stop the in-flight turn in `session`, killing the model stream (local or
 *  remote). The `runTurn` promise then resolves with whatever streamed so far. */
export const cancelTurn = (session: string) => invoke<void>("cancel_turn", { session });

/** Stop one `spawn_agents` fleet (named on its `fleet://started`) without
 *  ending the turn: its lanes settle with what they have and the model gets
 *  the partial report. Resolves false once the fleet has already ended. */
export const cancelFleet = (session: string, fleet: string) =>
  invoke<boolean>("cancel_fleet", { session, fleet });

/** Stop one running lane (one agent of a fleet); the rest of its fleet
 *  carries on. Resolves false once the lane has already ended. */
export const cancelAgent = (session: string, lane: string) =>
  invoke<boolean>("cancel_agent", { session, lane });

export const themeLocation = () => invoke<string | null>("theme_location");
export const setThemeLocation = (location: string | null) => invoke<void>("set_theme_location", { location });

/** Retry a turn that failed before replying (e.g. a 401 before an API key was
 *  set), continuing the same conversation. The failed attempt's user message is
 *  already recorded, so this re-drives it without duplicating it. Resolves with
 *  the assistant's final text, exactly like `runTurn`. */
export const retryTurn = (session: string) => invoke<string>("retry_turn", { session });

/** Run a turn that starts from background results (a generation, fleet, or
 *  shell task that finished while `session` was idle). Resolves null when
 *  nothing was pending. Call it on `turn://delivery-ready`. */
export const deliverPending = (session: string) => invoke<string | null>("deliver_pending", { session });

/** Stream rules for the active project: the user's own plus the repository's. */
export const listRules = () => invoke<RuleSets>("list_rules");

/** Rules worth offering to someone who has none, described in plain language. */
export const listRuleSuggestions = () => invoke<RuleSuggestion[]>("list_rule_suggestions");

/** Replace the user's rules (the page always sends the whole set). */
export const saveRules = (rules: RuleSpec[]) => invoke<void>("save_rules", { rules });

/** What `pattern` matches in `sample`, through the agent's own regex engine —
 *  never the browser's, which accepts constructs the agent rejects. */
export const checkRulePattern = (pattern: string, sample: string) =>
  invoke<PatternCheck>("check_rule_pattern", { pattern, sample });

/** Every file type a chat attachment can carry, grouped the way the backend
 *  classifies them (`AttachmentKind::from_extension` in harness-llm): images
 *  and PDFs reach the model directly; video and audio are references for the
 *  generation models. */
export const ATTACHMENT_FILTERS = [
  { name: "Images", extensions: ["png", "jpg", "jpeg", "gif", "webp", "bmp", "tiff", "heic"] },
  { name: "Video", extensions: ["mp4", "mov", "webm", "mkv", "avi", "m4v"] },
  { name: "Audio", extensions: ["mp3", "wav", "m4a", "aac", "ogg", "oga", "flac", "opus"] },
  { name: "PDFs", extensions: ["pdf"] },
];

/** Open a native file picker for anything a chat can attach, returning the
 *  chosen absolute paths (empty if the user cancels). These feed the same
 *  attachment flow as an OS file drop. */
export async function pickAttachments(): Promise<string[]> {
  const selected = await open({
    multiple: true,
    title: "Attach images, video, audio, or PDFs",
    // The first filter is the one the dialog applies, so it admits every
    // kind; the per-kind ones narrow the list on request.
    filters: [
      { name: "Images, video, audio & PDFs", extensions: ATTACHMENT_FILTERS.flatMap((f) => f.extensions) },
      ...ATTACHMENT_FILTERS,
    ],
  });
  if (!selected) return [];
  return Array.isArray(selected) ? selected : [selected];
}

/** Subscribe to OS file drops onto the window. Fires with the dropped absolute
 *  paths. Returns an unlisten function. */
/** A file dropped from the OS onto the chat, sent as bytes (the webview's
 *  native drag-drop hook is off so in-page drags work; without it a drop has
 *  no path). Written under the project's `.oxen-harness/dropped/`; resolves to
 *  the absolute path the attachment flow uses. */
export const stageDroppedFile = (name: string, bytes: Uint8Array) =>
  invoke<string>("stage_dropped_file", bytes, { headers: { "x-file-name": encodeURIComponent(name) } });

export const onFileDrop = (handler: (paths: string[]) => void) =>
  getCurrentWebview().onDragDropEvent((e) => {
    if (e.payload.type === "drop") handler(e.payload.paths);
  });

export const onToken = (handler: (e: TokenEvent) => void) =>
  listen<TokenEvent>("agent://token", (e) => handler(e.payload));

export const onTool = (handler: (e: ToolEvent) => void) =>
  listen<ToolEvent>("agent://tool", (e) => handler(e.payload));

/** A running tool's live output (a shell command streaming). */
export const onToolProgress = (handler: (e: ToolProgressEvent) => void) =>
  listen<ToolProgressEvent>("agent://tool-progress", (e) => handler(e.payload));

/** Streamed fragments of a tool call's JSON args (file/canvas content forming). */
export const onToolDelta = (handler: (e: ToolDeltaEvent) => void) =>
  listen<ToolDeltaEvent>("agent://tool-delta", (e) => handler(e.payload));

/** Fires at the end of each turn with the session's cumulative token count. */
export const onUsage = (handler: (e: UsageEvent) => void) =>
  listen<UsageEvent>("agent://usage", (e) => handler(e.payload));

/** Generation-speed readings for the model call in flight (~4×/s, then final). */
export const onThroughput = (handler: (e: ThroughputEvent) => void) =>
  listen<ThroughputEvent>("agent://throughput", (e) => handler(e.payload));

/** Fires when the agent did something on its own worth a line in the thread
 *  (a background task finished and its output went to the model). */
export const onNotice = (handler: (e: NoticeEvent) => void) =>
  listen<NoticeEvent>("agent://notice", (e) => handler(e.payload));

/** Fires when the transcript was compacted mid-turn to fit the context window. */
export const onCompacted = (handler: (e: CompactedEvent) => void) =>
  listen<CompactedEvent>("agent://compacted", (e) => handler(e.payload));

/** Fires when compression shrank (or, in audit mode, measured) a model call's
 *  request — per model call, carrying the session's running savings. */
export const onCompression = (handler: (e: CompressionEvent) => void) =>
  listen<CompressionEvent>("agent://compression", (e) => handler(e.payload));

/** Fires when a model call hit a transient provider/network error and is being
 *  retried with backoff — so the thread can show the hiccup instead of hanging. */
export const onRetry = (handler: (e: RetryEvent) => void) =>
  listen<RetryEvent>("agent://retry", (e) => handler(e.payload));

/** A turn ended — with its final reply, or with an error. Emitted for every
 *  turn; the store acts on it only for turns it rejoined after a reload
 *  (the ones it holds no `runTurn` promise for). */
export const onTurnCompleted = (handler: (e: TurnEndedEvent) => void) =>
  listen<{ session: string; text: string }>("turn://completed", (e) => handler(e.payload));
/** A turn began running (also the follow-up turn a stopped turn's queued
 *  messages run as). */
export const onTurnStarted = (handler: (session: string) => void) =>
  listen<{ session: string }>("turn://started", (e) => handler(e.payload.session));
/** A message handed over with `interject` just reached the model. */
export const onInterjected = (handler: (e: { session: string; text: string }) => void) =>
  listen<{ session: string; text: string }>("turn://interjected", (e) => handler(e.payload));
export const onTurnFailed = (handler: (e: TurnEndedEvent) => void) =>
  listen<{ session: string; error: string }>("turn://failed", (e) => handler(e.payload));

export const onQuestion = (handler: (q: QuestionPayload) => void) =>
  listen<QuestionPayload>("agent://question", (e) => handler(e.payload));

export const onCanvas = (handler: (e: CanvasEvent) => void) =>
  listen<CanvasEvent>("agent://canvas", (e) => handler(e.payload));

/** Fires when the model's `open_file` tool shows project files in the
 *  Editor/viewer dock. */
export const onOpenFile = (handler: (e: OpenFileEvent) => void) =>
  listen<OpenFileEvent>("agent://open-file", (e) => handler(e.payload));

/** Fires when the model starts writing a canvas, before its content arrives —
 *  so the panel can open in a "writing…" state. */
export const onCanvasWriting = (handler: (session: string) => void) =>
  listen<{ session: string }>("agent://canvas-writing", (e) => handler(e.payload.session));

export const answerQuestion = (id: string, answers: QuestionAnswer[]) =>
  invoke<void>("answer_question", { id, answers });

/** A gated tool call is waiting on the user's approval decision. */
export const onApprovalRequest = (handler: (e: ApprovalRequestEvent) => void) =>
  listen<ApprovalRequestEvent>("agent://approval-request", (e) => handler(e.payload));

/** Pending/resolved approval markers (the resolved one closes the card and
 *  leaves a notice line in the thread). */
export const onApproval = (handler: (e: ApprovalEvent) => void) =>
  listen<ApprovalEvent>("agent://approval", (e) => handler(e.payload));

/** Deliver the user's decision on a pending approval, unblocking the tool. */
export const answerApproval = (id: string, decision: ApprovalChoice, message?: string) =>
  invoke<void>("answer_approval", { id, answer: { decision, message: message ?? null } });

// ---- permissions (Settings → Permissions) -----------------------------------

/** The permission mode + allow/deny rules (global and active project). */
export const getPermissions = () => invoke<PermissionsView>("get_permissions");

/** Set the global default mode; applies to new and resumed chats. */
export const setPermissionMode = (mode: string) => invoke<void>("set_permission_mode", { mode });
/** Switch one chat's live mode (mid-turn included) without saving it as the
 *  default. Resolves to the mode now in force. */
export const setChatPermissionMode = (session: string, mode: PermissionMode) =>
  invoke<PermissionMode>("set_chat_permission_mode", { session, mode });

export const addPermissionRule = (
  scope: PermissionScope,
  kind: PermissionRuleKind,
  value: string,
) => invoke<void>("add_permission_rule", { scope, kind, value });

export const removePermissionRule = (
  scope: PermissionScope,
  kind: PermissionRuleKind,
  value: string,
) => invoke<void>("remove_permission_rule", { scope, kind, value });

// ---- code review (the configurable find → verify → report pipeline) --------

/** Run the code-review pipeline in `session`'s workspace: uncommitted changes,
 *  or PR-style against `baseBranch`. Streams `review://progress` / `review://token`
 *  / `review://tool`; on success the findings are already injected into the
 *  session as a settled exchange. `cancelTurn(session)` stops it. */
export const runCodeReview = (session: string, baseBranch?: string) =>
  invoke<CodeReviewRunResult>("run_code_review", { session, baseBranch: baseBranch ?? null });

/** The study game's profile for the project `session` is rooted in: the
 *  understanding level and mastery per territory. */
export const studyProfile = (session: string) => invoke<StudyProfile>("study_profile", { session });

/** Questions for one stretch of a study run. Rejects with the reason when the
 *  mode has nothing to ask about. Never waits on the chat's turn. */
export const studyBatch = (session: string, request: StudyBatchRequest) =>
  invoke<StudyBatch>("study_batch", { session, request });

/** Grade an answer and record it; resolves with the grade and the new profile. */
export const studyAnswer = (session: string, request: StudyAnswerRequest) =>
  invoke<StudyAnswerResult>("study_answer", { session, request });

/** Retire a question the player says is wrong and strike its answers from the
 *  record; resolves with the profile without them. */
export const studyFlag = (session: string, questionId: string) =>
  invoke<StudyProfile>("study_flag", { session, request: { question_id: questionId } });

/** The study / smol / summary model overrides. */
export const getModelRoles = () => invoke<ModelRoles>("get_model_roles");

/** Assign a role's model, or clear it with `null` (it then falls back). */
export const setModelRole = (role: ModelRole, model: string | null) =>
  invoke<ModelRoles>("set_model_role", { role, model });

/** The saved code-review pipeline (steps + findings cap), for Settings. */
export const getCodeReviewConfig = () => invoke<CodeReviewConfig>("get_code_review_config");

/** Persist the pipeline; applies to the next review (CLI and desktop share it). */
export const saveCodeReviewConfig = (config: CodeReviewConfig) =>
  invoke<void>("save_code_review_config", { config });

/** The built-in default pipeline, for "reset to defaults". */
export const defaultCodeReviewConfig = () =>
  invoke<CodeReviewConfig>("default_code_review_config");

/** Fires when a running review moves to its next pipeline step. */
export const onCodeReviewProgress = (handler: (e: CodeReviewProgressEvent) => void) =>
  listen<CodeReviewProgressEvent>("review://progress", (e) => handler(e.payload));

/** Streamed text from the current review step's agent (live activity feed). */
export const onCodeReviewToken = (handler: (e: CodeReviewTokenEvent) => void) =>
  listen<CodeReviewTokenEvent>("review://token", (e) => handler(e.payload));

/** Fires when the current review step's agent invokes a tool. */
export const onCodeReviewTool = (handler: (e: CodeReviewToolEvent) => void) =>
  listen<CodeReviewToolEvent>("review://tool", (e) => handler(e.payload));

// ---- fleets (N parallel subagents: review fan-out or spawn_agents) ----------

/** A fleet of parallel subagents is spinning up in a session. */
export const onFleetStarted = (handler: (e: FleetStartedEvent) => void) =>
  listen<FleetStartedEvent>("fleet://started", (e) => handler(e.payload));

/** One fleet lane changed state (started / done / failed). */
export const onFleetAgent = (handler: (e: FleetAgentEvent) => void) =>
  listen<FleetAgentEvent>("fleet://agent", (e) => handler(e.payload));

/** Live activity from one fleet lane (streamed text, a tool, token counts). */
export const onFleetActivity = (handler: (e: FleetActivityEvent) => void) =>
  listen<FleetActivityEvent>("fleet://agent-activity", (e) => handler(e.payload));

// ---- media generation ---------------------------------------------------------

/** The project's image/video generations, newest first (cold load; live
 *  updates arrive on `media://changed`). */
export const listMedia = (root: string) => invoke<MediaItem[]>("list_media", { root });

/** Cancel an in-flight generation by its hub id. */
export const cancelMedia = (id: string) => invoke<void>("cancel_media", { id });
/** Remove a failed, cancelled, or timed-out generation from a project's gallery. */
export const deleteMedia = (root: string, id: string) => invoke<void>("delete_media", { root, id });

export const getMediaPrefs = () => invoke<MediaPrefs>("get_media_prefs");

/** Persist the media preferences; applies to new (and resumed) chats. */
export const setMediaPrefs = (prefs: MediaPrefs) => invoke<void>("set_media_prefs", { prefs });

/** The hub's image/video models for pickers (`kind` = image | video). The
 *  catalog is cached for a day; `refresh` refetches it from the hub. */
export const listMediaModels = (kind?: "image" | "video", refresh = false) =>
  invoke<MediaModelSummary[]>("list_media_models", { kind: kind ?? null, refresh });

/** Where the project's generations go on the hub. */
export const mediaDestination = (root: string) =>
  invoke<MediaDestination>("media_destination", { root });

/** Send the project's generations to `repo` (`namespace/name`) — rejected
 *  with the hub's reason unless the key can write there or create it — or,
 *  with null, back to the default. Applies to the next generation. */
export const setMediaDestination = (root: string, repo: string | null) =>
  invoke<MediaDestination>("set_media_destination", { root, repo });

/** The namespaces and repositories the API key can send generations to. */
export const listMediaNamespaces = () => invoke<MediaNamespace[]>("list_media_namespaces");

/** System memory, the app's local model servers, and the last memory
 *  notice — what the memory meter shows. */
export const memoryStatus = () => invoke<MemoryStatus>("memory_status");
/** Quit an app a memory notice named; resolves to the memory it held. */
export const quitMemoryHog = (name: string) => invoke<number>("quit_memory_hog", { name });

/** The on-device image models, their engine, and free disk. */
export const localMediaStatus = () => invoke<LocalMediaStatus>("local_media_status");

/** Download an on-device image model; progress arrives on
 *  `local-media://progress`, and the promise settles when it ends. */
export const pullLocalMedia = (id: string) => invoke<void>("pull_local_media", { id });

export const cancelLocalMediaPull = (id: string) => invoke<void>("cancel_local_media_pull", { id });

/** Delete an image model's weights; resolves to the bytes freed. */
export const removeLocalMedia = (id: string) => invoke<number>("remove_local_media", { id });

export const onLocalMediaProgress = (handler: (e: LocalMediaProgressEvent) => void) =>
  listen<LocalMediaProgressEvent>("local-media://progress", (e) => handler(e.payload));

/** A local model and memory: a load warned about or refused, or a running
 *  model the watchdog stopped to protect the machine. */
export const onMemoryNotice = (handler: (e: MemoryNotice) => void) =>
  listen<MemoryNotice>("memory://notice", (e) => handler(e.payload));

/** The project's media library changed (a generation queued, progressed,
 *  finished, or failed). Carries the whole list. */
export const onMediaChanged = (handler: (e: MediaChangedEvent) => void) =>
  listen<MediaChangedEvent>("media://changed", (e) => handler(e.payload));

/** A chat's background tasks changed (one started, ended, or was killed). */
export const onTasksChanged = (handler: (e: TasksChangedEvent) => void) =>
  listen<TasksChangedEvent>("tasks://changed", (e) => handler(e.payload));

// ---- combos, stages and plan mode ------------------------------------------

/** Every combo the chat can pick: the user's, then its project's. */
export const listCombos = (session: string) => invoke<ComboEntry[]>("list_combos", { session });
/** Save a combo (the user's by default) and get the refreshed list back. */
export const saveCombo = (session: string, combo: Combo, scope: "user" | "project" = "user") =>
  invoke<ComboEntry[]>("save_combo", { session, combo, scope });
export const updateSessionCombo = (session: string, previous: ComboEntry, combo: Combo) =>
  invoke<[ComboEntry[], SessionInfo]>("update_session_combo", { session, previous, combo, scope: previous.scope });
/** Delete a saved combo. Chats already on it keep their own copy. */
export const deleteCombo = (session: string, name: string, scope: "user" | "project" = "user") =>
  invoke<ComboEntry[]>("delete_combo", { session, name, scope });
/** Put a chat on a saved combo, or take it off its combo with null. Like a
 *  model pick, it becomes what new chats start on. */
export const setSessionCombo = (session: string, name: string | null) =>
  invoke<SessionInfo>("set_session_combo", { session, name });
/** Move a chat to a stage of its combo by hand. */
export const setSessionStage = (session: string, stage: ComboStage) =>
  invoke<SessionInfo>("set_session_stage", { session, stage });
/** Turn plan mode on or off: on, the tree is read-only and the model plans. */
export const setPlanMode = (session: string, on: boolean) =>
  invoke<SessionInfo>("set_plan_mode", { session, on });
export const pendingPlan = (session: string) =>
  invoke<Pick<PlanReadyEvent, "path" | "text"> | null>("pending_plan", { session });
/** Approve a chat's plan (the newest, or the one at `path` in its plans
 *  directory). Pass `text`, the plan as the user was shown it: if the file
 *  has changed since, the call is refused and `plan://ready` arrives again
 *  with the plan as it reads now. Send the returned `prompt` as the chat's
 *  next turn to run it. */
export const approvePlan = (session: string, path?: string, text?: string) =>
  invoke<ApprovedPlan>("approve_plan", { session, path: path ?? null, text: text ?? null });
/** Spend from the usage ledger grouped by stage, model, combo, session, day
 *  or kind: one chat and its subagents, or everything with no session. */
export const usageReport = (by: string, session?: string) =>
  invoke<UsageReport>("usage_report", { by, session: session ?? null });
export const onStageChanged = (handler: (e: StageChangedEvent) => void) =>
  listen<StageChangedEvent>("session://stage", (e) => handler(e.payload));
export const onPlanMode = (handler: (e: PlanModeEvent) => void) =>
  listen<PlanModeEvent>("session://plan-mode", (e) => handler(e.payload));
export const onPlanReady = (handler: (e: PlanReadyEvent) => void) =>
  listen<PlanReadyEvent>("plan://ready", (e) => handler(e.payload));

/** Background work finished and is waiting to reach the model; an idle chat
 *  delivers it with `deliverPending`. */
export const onDeliveryReady = (handler: (session: string) => void) =>
  listen<{ session: string }>("turn://delivery-ready", (e) => handler(e.payload.session));

/** Where the turn's tree budget stands, after a lane's spend changed. */
export const onFleetBudget = (handler: (e: FleetBudgetEvent) => void) =>
  listen<FleetBudgetEvent>("fleet://budget", (e) => handler(e.payload));

/** The fleet finished; its lanes panel closes. */
export const onFleetCompleted = (handler: (e: { session: string; fleet: string }) => void) =>
  listen<{ session: string; fleet: string }>("fleet://completed", (e) => handler(e.payload));

// ---- live preview (dev servers) ---------------------------------------------

/** Fires whenever a session's dev server changes lifecycle phase. */
export const onPreviewStatus = (handler: (e: PreviewEvent) => void) =>
  listen<PreviewEvent>("preview://status", (e) => handler(e.payload));

/** Fires when the preview page hits a JavaScript error (the "Fix it" banner). */
export const onPreviewConsole = (handler: (e: PreviewConsoleEvent) => void) =>
  listen<PreviewConsoleEvent>("preview://console", (e) => handler(e.payload));

// Attach and detach must not reorder: the native webview paints above ALL DOM,
// so a detach (hide, for an overlay) that lands *before* a slow first attach
// (which creates the webview) would leave the preview covering the overlay.
// Tauri gives no ordering guarantee across invokes — async commands run
// concurrently — so both go through one promise chain.
let previewQueue: Promise<unknown> = Promise.resolve();
const queuePreview = <T,>(op: () => Promise<T>): Promise<T> => {
  const next = previewQueue.then(op, op);
  // Keep the chain alive regardless of failures.
  previewQueue = next.catch(() => {});
  return next;
};

/** Show the session's preview webview over the placeholder rect (CSS pixels).
 *  Creates the native webview on first call; later calls reposition it. */
export const previewAttach = (session: string, bounds: PreviewBounds) =>
  queuePreview(() => invoke<void>("preview_attach", { session, bounds }));

/** Hide all preview webviews (tab switched away, overlay opened, pane closed). */
export const previewDetach = () => queuePreview(() => invoke<void>("preview_detach"));

/** Reload the session's preview page (manual refresh). */
export const previewReload = (session: string) => invoke<void>("preview_reload", { session });

/** Stop the session's dev server and drop its preview webview. */
export const previewStop = (session: string) => invoke<void>("preview_stop", { session });

/** Open the session's running app in the system browser (pop-out). */
export const previewOpenExternal = (session: string) =>
  invoke<void>("preview_open_external", { session });

/** The session's dev-server status, if one was started (cold-mount sync). */
export const previewStatus = (session: string) =>
  invoke<PreviewStatus | null>("preview_status", { session });

/** Status of every session's dev server (sidebar chips / settings). */
export const previewStatuses = () => invoke<[string, PreviewStatus][]>("preview_statuses");

/** Restart the session's dev server from its last/saved command (no agent turn). */
export const previewRestart = (session: string) =>
  invoke<void>("preview_restart", { session });

/** The persisted live-preview preferences (Settings → Preview). */
export const getPreviewPrefs = () => invoke<PreviewPrefs>("get_preview_prefs");

/** Persist auto-verify; applies to newly built (or resumed) agents. */
export const setPreviewAutoVerify = (autoVerify: boolean) =>
  invoke<void>("set_preview_auto_verify", { autoVerify });

// ---- link browser (chat links open in the side panel) -----------------------

/** Fires when the backend's navigation guard cancelled a main-webview
 *  navigation — show `url` in the link-browser side panel instead. */
export const onBrowserOpen = (handler: (url: string) => void) =>
  listen<{ url: string }>("browser://open", (e) => handler(e.payload.url));

/** Show the link-browser webview over the placeholder rect (CSS pixels),
 *  pointed at `url`. Shares the preview's ordering queue: both are native
 *  webviews whose attach/detach must not reorder around overlays. */
export const browserAttach = (url: string, bounds: PreviewBounds) =>
  queuePreview(() => invoke<void>("browser_attach", { url, bounds }));

/** Hide the link-browser webview (pane unmounted, overlay opened). */
export const browserDetach = () => queuePreview(() => invoke<void>("browser_detach"));

/** Destroy the link-browser webview (the user closed the pane). */
export const browserClose = () => queuePreview(() => invoke<void>("browser_close"));

/** Reload the link-browser's current page. */
export const browserReload = () => invoke<void>("browser_reload");

/** Open a URL in the system browser; omit it to pop out the page the
 *  link-browser pane is currently showing. */
export const openExternal = (url?: string) => invoke<void>("open_external", { url });

/** Compare this app with the newest desktop release on GitHub. `force`
 *  skips the hour-long cache the launch check uses. */
export const checkForUpdate = (force: boolean) => invoke<UpdateStatus>("check_for_update", { force });
/** Download, verify, and install the newest release, then relaunch. Only
 *  settles when it fails: success restarts the app out from under it. */
export const installUpdate = () => invoke<void>("install_update");

// ---- connection settings ---------------------------------------------------

/** Current Oxen API key + host overrides, with context for the Settings page. */
export const getConnection = () => invoke<ConnectionView>("get_connection");

/** The billing page of the account the key spends from, or null when the
 *  endpoint isn't Oxen's own hub. */
export const getTopUpUrl = () => invoke<string | null>("get_top_up_url");

/** Persist the Oxen API key + host (and Brave web-search key) and rebuild the
 *  agent. Blank fields fall back to env / CLI login. Resolves with the new
 *  session info. */
export const setConnection = (host: string, apiKey: string, braveApiKey: string) =>
  invoke<SessionInfo>("set_connection", { host, apiKey, braveApiKey });

/** Save just the Brave Search API key and apply it to the running agent without
 *  rebuilding it — so a failed web search can be retried in the same chat. */
export const configureBraveKey = (key: string) =>
  invoke<void>("configure_brave_key", { key });

/** Save the Oxen API key and authenticate `session`'s agent in place (no new
 *  session), so a turn that failed with a 401 can be retried inline in the same
 *  chat. Pair with `retryTurn` to re-drive the failed turn. */
export const configureOxenKey = (session: string, key: string) =>
  invoke<void>("configure_oxen_key", { session, key });

// ---- local models ----------------------------------------------------------

/** Installed local models, total disk used, and the runtime status. */
export const installedLocalModels = () => invoke<InstalledView>("installed_local_models");
/** The machine's compute profile, for hardware-aware recommendations. */
export const detectHardware = () => invoke<HardwareProfile>("detect_hardware");
/** Status of the self-managed llama.cpp runtime. */
export const runtimeStatus = () => invoke<RuntimeStatus>("runtime_status");
/** Download + set up the managed `llama-server` (streams `runtime://install`). */
export const installRuntime = () => invoke<void>("install_runtime");
/** The setup catalog: curated models, fit + quant annotated. */
export const listModelCatalog = () => invoke<CatalogModel[]>("list_model_catalog");
/** Resolve a pasted Hugging Face repo/GGUF link into an annotated model. */
export const resolveHfModel = (input: string) =>
  invoke<CatalogModel>("resolve_hf_model", { input });
/** Search the Hugging Face hub for GGUF repos. */
export const searchHfModels = (query: string) => invoke<HfHit[]>("search_hf_models", { query });
/** Whether a Hugging Face token is saved (for gated repos). */
export const hfTokenPresent = () => invoke<boolean>("hf_token_present");
/** Save (or clear) the Hugging Face token. */
export const setHfToken = (token: string) => invoke<void>("set_hf_token", { token });
/** Download a specific model (a chosen quant), streaming `models://progress`. */
export const downloadModel = (model: ModelRef) => invoke<void>("download_model", { model });
/** Stop an in-flight model download (aborts the stream, reclaims the `.part`).
 *  The pending `downloadModel` invoke then rejects with "download cancelled". */
export const cancelDownload = (id: string) => invoke<void>("cancel_download", { id });
/** Delete a downloaded local model by id. */
export const removeModel = (id: string) => invoke<void>("remove_model", { id });
/** Switch the current session to a downloaded local model (starts a fresh chat). */
export const useLocalModel = (id: string) => invoke<SessionInfo>("use_local_model", { id });

// ---- cloud models ----------------------------------------------------------

/** The cloud models as last fetched: the endpoint's agent models, newest
 *  first, then the user's additions. Never waits on the network. */
export const listCloudModels = () => invoke<CloudModel[]>("list_cloud_models");
/** Fetch the endpoint's catalog; resolves with the updated cloud models. */
export const refreshCloudModels = () => invoke<CloudModel[]>("refresh_cloud_models");
/** Add (or rename) a custom cloud model; resolves with the updated catalog. */
export const addCloudModel = (id: string, name: string) =>
  invoke<CloudModel[]>("add_cloud_model", { id, name });
/** Remove a cloud model the user added; resolves with the updated catalog. */
export const removeCloudModel = (id: string) =>
  invoke<CloudModel[]>("remove_cloud_model", { id });
/** Search the configured endpoint's hosted model catalog — pricing and
 *  descriptions included (empty query = the full catalog). */
export const searchOxenModels = (query: string) =>
  invoke<OxenModelHit[]>("search_oxen_models", { query });
/** Switch one chat to a cloud model, continuing the same conversation.
 *  `session` names the chat — each tab owns its model — and defaults to the
 *  backend's current one. Other chats keep their models; as the model last
 *  chosen, it becomes what new chats (and the next launch) start on.
 *  Resolves with that chat's info. */
export const setModel = (model: string, session?: string) =>
  invoke<SessionInfo>("set_model", { model, session });

/** Run one chat's model on a provider service tier (e.g. `ultrafast`), or on
 *  its default with null. Only a tier the catalog lists for that model is
 *  accepted; a model switch resets it. Resolves with that chat's info. */
export const setServiceTier = (session: string, tier: string | null) =>
  invoke<SessionInfo>("set_service_tier", { session, tier });

/** Switch one chat to a downloaded local model in place. Nothing loads until
 *  the chat is sent to. Unlike `useLocalModel` it opens no new chat; like any
 *  model choice it becomes what new chats start on. Resolves with that
 *  chat's info. */
export const setLocalModel = (session: string, id: string) =>
  invoke<SessionInfo>("set_local_model", { session, id });

export const onModelProgress = (handler: (p: DownloadProgress) => void) =>
  listen<DownloadProgress>("models://progress", (e) => handler(e.payload));

export const onRuntimeInstall = (handler: (e: RuntimeInstallEvent) => void) =>
  listen<RuntimeInstallEvent>("runtime://install", (e) => handler(e.payload));

/** Phases of switching to a local model (runtime init → loading → ready). */
export const onLocalStatus = (handler: (e: LocalStatus) => void) =>
  listen<LocalStatus>("local://status", (e) => handler(e.payload));

// ---- themes ----------------------------------------------------------------

export const listThemes = () => invoke<ThemeSummary[]>("list_themes");
export const activeTheme = () => invoke<Theme>("active_theme");
export const useTheme = (name: string) => invoke<Theme>("use_theme", { name });
export const importTheme = (contents: string) => invoke<Theme>("import_theme", { contents });
export const exportTheme = (name: string) => invoke<string>("export_theme", { name });
export const removeTheme = (name: string) => invoke<void>("remove_theme", { name });
export const newTheme = (brief: string) => invoke<Theme>("new_theme", { brief });

export const agentPatch = (session: string, lane: string) => invoke<string>("agent_patch", { session, lane });
export const followUpAgent = (session: string, lane: string, text: string) => invoke<string>("follow_up_agent", { session, lane, text });
export const applyAgentPatch = (session: string, lane: string, patch: string) => invoke<void>("apply_agent_patch", { session, lane, patch });

export const workbenchRequest = <T>(session: string, action: string, payload: Record<string, unknown> = {}) =>
  invoke<T>("workbench_request", { session, action, payload });
export const onViewOpen = (handler: (event: { session: string; view: string; path?: string }) => void) =>
  listen<{ session: string; view: string; path?: string }>("view://open", (event) => handler(event.payload));

export const viewPackagesRequest = <T>(action:string, payload:Record<string,unknown> = {}) => invoke<T>("view_packages_request",{action,...payload});
export const viewPackageMount = (
  session: string,
  id: string,
  path: string | undefined,
  bounds: { x: number; y: number; width: number; height: number },
  development = false,
) => invoke<string>("view_package_mount", {
  options: {
    session, id, path, bounds, development,
    theme: Object.fromEntries(
      ["--bg", "--surface", "--surface-2", "--text", "--text-secondary", "--text-tertiary", "--accent", "--border", "--font-ui"]
        .map(key => [key, getComputedStyle(document.documentElement).getPropertyValue(key)]),
    ),
  },
});
export const viewPackageMove = (label:string,bounds:{x:number;y:number;width:number;height:number},visible:boolean) => invoke<void>("view_package_move",{label,bounds,visible});
export const viewPackageClose = (label:string) => invoke<void>("view_package_close",{label});

export const onViewContext = (handler:(event:{session:string;path?:string;text:string})=>void) => listen<{session:string;path?:string;text:string}>("view://context",event=>handler(event.payload));
