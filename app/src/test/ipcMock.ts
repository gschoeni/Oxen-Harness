// A controllable mock of `src/lib/ipc`. Test files swap the real module for this
// with `vi.mock("../../lib/ipc", () => import("../../test/ipcMock"))`, then drive
// behavior via the exported `vi.fn`s (e.g. `runTurn.mockResolvedValueOnce`) and
// simulate backend events with `emit("token", "...")`.

import { vi } from "vitest";
import type {
  ApprovedPlan,
  Combo,
  ComboEntry,
  ComboInfo,
  ComboStage,
  UsageReport,
  UpdateStatus,
  CatalogModel,
  CloudModel,
  CodeReviewRunResult,
  CompressionMode,
  PermissionMode,
  ConnectionView,
  HardwareProfile,
  HfHit,
  InstalledView,
  ThreadSnapshot,
  OxenModelHit,
  PatternCheck,
  Project,
  RuleSets,
  RuleSpec,
  RuleSuggestion,
  RuntimeStatus,
  StartProjectInput,
  SessionInfo,
  SessionView,
  StageRun,
  Theme,
  ThemeSummary,
  AgentSummary,
  TaskSummary,
  LocalMediaStatus,
  MediaItem,
  MediaDestination,
  MediaModelSummary,
  MediaNamespace,
  MemoryStatus,
  MediaPrefs, UsageBreakdown,
  ModelRole,
  ModelRoles,
  StudyAnswerRequest,
  StudyAnswerResult,
  StudyBatch,
  StudyBatchRequest,
  StudyProfile } from "../lib/types";

// ---- event plumbing --------------------------------------------------------

type Handler = (arg: unknown) => void;
const handlers: Record<string, Handler[]> = {};

function listener(event: string) {
  return vi.fn((h: Handler) => {
    (handlers[event] ??= []).push(h);
    return Promise.resolve(() => {
      handlers[event] = (handlers[event] || []).filter((x) => x !== h);
    });
  });
}

/** Fire a simulated backend event to all current subscribers. */
export function emit(event: string, payload: unknown) {
  (handlers[event] || []).forEach((h) => h(payload));
}

// ---- sample fixtures -------------------------------------------------------

export const sampleTheme: Theme = {
  meta: { name: "Oregon Trail", author: "", description: "A dusty wagon trail." },
  palette: {
    title: "#e8d9b5",
    primary: "#c08457",
    secondary: "#8a7a5c",
    text: "#f6f4ef",
    muted: "#888379",
    danger: "#ff5d57",
    link: "#6aa6ff",
    background: "#1a1917",
    surface: "#211f1d",
    border: "#332f2c",
  },
  voice: {
    prompt_icon: "🐂",
    prompt_label: "trail ❯",
    spinner_glyphs: ["⠋", "⠙"],
    thinking: ["Fording the river"],
    tool_verbs: { default: ["Working the trail"] },
    deaths: ["You have died of dysentery."],
    wordmark: "OXEN TRAIL",
    pre_tagline: "～ The ～",
    subtitle: "an open source agentic coding trail · powered by Oxen.ai",
    flavor_top: [["Departing", "Independence, Missouri · 1848"]],
    flavor_bottom: [
      ["Date", "March 21, 1848"],
      ["Weather", "warm"],
    ],
    bottom_hint: "Press RETURN to size up the situation",
  },
  style: {
    font_display: '"PixelHead", monospace',
    font_body: "-apple-system, sans-serif",
    font_mono: '"PixelRead", monospace',
    display_transform: "uppercase",
    display_spacing: "0.02em",
    radius: "3px",
    border_width: "2px",
    shadow: "pixel",
    hero: "pixel",
    scene: "trail",
  },
};

export const sampleSession: SessionInfo = {
  model: "claude-opus-4-8",
  workspace: "/Users/dev/project",
  session_id: "current-session-id",
  tokens_used: 0,
  context_tokens: 0,
  context_window: 128000,
  compression_mode: "off",
  permission_mode: "relaxed",
};

export const sampleHardware: HardwareProfile = {
  ram_bytes: 16_000_000_000,
  vram_bytes: null,
  accelerator: "metal",
  chip_label: "Apple M2",
  usable_budget: 12_000_000_000,
};

export const sampleRuntime: RuntimeStatus = {
  binary: "/Users/dev/.oxen-harness/runtime/llama.cpp/llama-b10002/llama-server",
  source: "managed",
  managed_version: "b10002",
  can_manage: true,
};

export const sampleInstalled: InstalledView = {
  models: [
    {
      id: "qwen3-8b-q4-k-m",
      display: "Qwen3 8B · Q4_K_M",
      params: "8B",
      quant: "Q4_K_M",
      context: 40960,
      size_bytes: 5_000_000_000,
      origin: { kind: "huggingface", repo: "bartowski/x", file: "x.gguf", revision: "main" },
    },
  ],
  total_disk_bytes: 5_000_000_000,
  dir: "/Users/dev/.oxen-harness/models",
  runtime: sampleRuntime,
  disk_total: 500_000_000_000,
  disk_free: 220_000_000_000,
};

export const sampleCloudModels: CloudModel[] = [
  { id: "claude-opus-4-8", name: "Claude Opus 4.8", selected: true, hosted: false, custom: true },
  { id: "claude-sonnet-4-6", name: "Claude Sonnet 4.6", selected: false, hosted: true, custom: false },
];

export const sampleOxenHits: OxenModelHit[] = [
  {
    id: "claude-sonnet-4-6",
    name: "Claude Sonnet 4.6",
    developer: "Anthropic",
    summary: "Balanced performance and speed",
    description: "Anthropic's **balanced** model.",
    endpoint: "/chat/completions",
    pricing: { input_cost_per_token: 3e-6, output_cost_per_token: 1.5e-5 },
    inputs: ["text", "image"],
    outputs: ["text"],
    context_length: 1_000_000,
    max_output_tokens: 64_000,
    released_at: "2026-02-17",
  },
  {
    id: "muse-spark-1-1",
    name: "Muse Spark 1.1",
    developer: "Muse",
    summary: "Fast and cheap",
    description: "A speedy little model.",
    endpoint: "/chat/completions",
    pricing: { input_cost_per_token: 2.5e-7, output_cost_per_token: 1e-6 },
    inputs: ["text"],
    outputs: ["text"],
    context_length: null,
    max_output_tokens: null,
    released_at: "2026-09-02",
  },
  {
    id: "pix-gen",
    name: "Pix Gen",
    developer: "Pix",
    summary: "Text-to-image",
    description: "",
    endpoint: "/images/generate",
    pricing: null,
    inputs: ["text"],
    outputs: ["image"],
    context_length: null,
    max_output_tokens: null,
    released_at: null,
  },
];

export const sampleThemes: ThemeSummary[] = [
  {
    name: "Oregon Trail",
    slug: "oregon-trail",
    description: "A dusty wagon trail.",
    builtin: true,
    installed: false,
    active: true,
  },
  {
    name: "Midnight",
    slug: "midnight",
    description: "Sleek and dark.",
    builtin: true,
    installed: false,
    active: false,
  },
  {
    name: "My Custom",
    slug: "my-custom",
    description: "A user theme.",
    builtin: false,
    installed: true,
    active: false,
  },
];

export const sampleConnection: ConnectionView = {
  host: "hub.oxen.ai",
  api_key: "sk-test",
  brave_api_key: "",
  default_host: "hub.oxen.ai",
  env_key_available: true,
};

const emptyView: SessionView = { info: sampleSession, messages: [], running: false };

// ---- mocked command + event functions --------------------------------------

export const loadUiState = vi.fn(async () => null as Record<string, unknown> | null);
export const loadFeatureFlags = vi.fn(async () => ({
  workbench_customization: false,
  workflows: false,
  advanced_settings: false,
}));
export const saveUiState = vi.fn(async (_state: Record<string, unknown>) => {});
export const manageMemory = vi.fn<typeof import("../lib/ipc").manageMemory>().mockResolvedValue("Saved.");
export const memoryInbox = vi.fn<typeof import("../lib/ipc").memoryInbox>().mockResolvedValue({ available: [], saved: [], warnings: [] });
export const memoryDestination = vi.fn<typeof import("../lib/ipc").memoryDestination>();
export const adviseMemories = vi.fn<typeof import("../lib/ipc").adviseMemories>();
export const onMemoriesUsed = listener("memoriesUsed");
export const reviewMemories = vi.fn<typeof import("../lib/ipc").reviewMemories>();
export const sessionInfo = vi.fn(async () => sampleSession);
export const listSessions = vi.fn(async () => []);
export const listAgents = vi.fn(async (): Promise<AgentSummary[]> => []);
export const interjectAgent = vi.fn(async () => true);
// No turn to steer by default, so a queued prompt waits for the turn's end
// unless a test opts into mid-turn delivery.
export const interject = vi.fn(async (_session: string, _text: string) => false);
export const retractInterjections = vi.fn(async (_session: string) => [] as string[]);
export const listTasks = vi.fn(async (): Promise<TaskSummary[]> => []);
export const killBackgroundTask = vi.fn(async () => "killed");
export const totalTokensUsed = vi.fn(async () => 0);
export const totalCostUsd = vi.fn(async () => null as number | null);
export const modelUsageBreakdown = vi.fn(async () => ({
  rows: [] as { model: string; source: "oxen_cloud" | "unpriced"; prompt_tokens: number; completion_tokens: number; cost_usd: number | null }[],
  total_cost_usd: 0,
  prompt_tokens: 0,
  completion_tokens: 0,
  has_unpriced_usage: false,
}));
export const sessionTreeUsage = vi.fn(async () => null as UsageBreakdown | null);
export const dailyUsage = vi.fn(async () => [] as { date: string; prompt_tokens: number; completion_tokens: number }[]);
export const sessionMessages = vi.fn(async () => [] as unknown[]);
export const sessionStages = vi.fn(async () => [] as StageRun[]);
export const toolDefinitions = vi.fn(async () => [] as unknown[]);
export const listTools = vi.fn(async () => [] as unknown[]);
export const setToolEnabled = vi.fn(async () => {});
export const setToolDescription = vi.fn(async () => {});
export const getCompressionMode = vi.fn(async (): Promise<CompressionMode> => "off");
export const setCompressionMode = vi.fn(async (mode: CompressionMode) => ({
  ...sampleSession,
  compression_mode: mode,
}));
export const totalTokensSaved = vi.fn(async () => 0);
export const addCustomTool = vi.fn(async () => {});
export const removeCustomTool = vi.fn(async () => {});
export const listSkills = vi.fn(async () => [] as unknown[]);
export const listRules = vi.fn(
  async (): Promise<RuleSets> => ({
    user: [],
    project: [],
    project_path: ".oxen-harness/rules.json",
  }),
);
export const saveRules = vi.fn(async (_rules: RuleSpec[]) => {});
export const listRuleSuggestions = vi.fn(
  async (): Promise<RuleSuggestion[]> => [
    {
      title: "Don't force-push",
      why: "Rewriting shared history costs other people their work.",
      catches: "git push --force",
      group: "Any project",
      rule: {
        name: "no-force-push",
        when: "push\\s+--force",
        scope: ["tool"],
        message: "Don't force-push.",
        interrupt: true,
        repeat: "once",
        enabled: true,
      },
    },
  ],
);
export const checkRulePattern = vi.fn(
  async (pattern: string, sample: string): Promise<PatternCheck> => {
    // The real check runs Rust's regex engine; for tests a plain indexOf over
    // the literal pattern exercises the match/no-match branches.
    const at = sample.indexOf(pattern);
    return { error: null, matches: at >= 0 ? [[at, at + pattern.length]] : [] };
  },
);
export const createSkill = vi.fn(async () => {});
export const renameSkill = vi.fn(async () => {});
export const saveSkill = vi.fn(async () => {});
export const deleteSkill = vi.fn(async () => {});
export const exportSkill = vi.fn(async () => {});
export const importSkill = vi.fn(async () => "");
export const pickSkillExportPath = vi.fn(async () => null as string | null);
export const pickSkillFile = vi.fn(async () => null as string | null);
export const setSkillEnabled = vi.fn(async () => {});
export const exportFinetuning = vi.fn(async () => 0);
export const pickExportPath = vi.fn(async () => null as string | null);
export const importSourcesScan = vi.fn(
  async () => [] as { source: string; available: number; imported: number }[],
);
export const importExternal = vi.fn(async () => ({ imported: 0, updated: 0, skipped: 0 }));
export const attachmentPath = vi.fn(async (path: string) => (path.startsWith("/") ? path : `/ws/${path}`));
export const newSession = vi.fn(async () => ({ ...sampleSession, session_id: "new-session-id" }));
export const resumeSession = vi.fn(async () => emptyView);
export const deleteSession = vi.fn(async () => {});
export const listProjects = vi.fn(async () => [] as Project[]);

export const setReviewStatus = vi.fn(async () => {});
export const setReviewStatusMany = vi.fn(async () => 0);

// ---- threads ---------------------------------------------------------------

export const emptyThreads: ThreadSnapshot = { entries: [], running: [] };
export const threadsSnapshot = vi.fn(async () => ({ ...emptyThreads }));
export const sessionFinish = vi.fn(async (_id: string) => Math.floor(Date.now() / 1000));
export const sessionReopen = vi.fn(async (_id: string) => {});
export const sessionMarkSeen = vi.fn(async (_id: string) => Math.floor(Date.now() / 1000));
export const renameSession = vi.fn(async (_id: string, _title: string) => {});
export const rewindPoints = vi.fn(async (_id?: string) => [] as { turn_seq: number; preview: string }[]);
export const rewindPlan = vi.fn(async (_id?: string, _turnSeq?: number) => ({
  changes: [] as { path: string; action: "revert" | "remove" | "recreate" }[],
}));
export const rewindSession = vi.fn(async (_id?: string, _turnSeq?: number, _restoreFiles?: boolean) => ({
  view: { info: { ...sampleSession, session_id: "fork" }, messages: [], running: false },
  restored: [] as { path: string; action: "revert" | "remove" | "recreate" }[],
  undo_token: null as string | null,
}));
export const undoRewind = vi.fn(async (_id?: string, _undoToken?: string) => [] as { path: string; action: string }[]);
export const openProject = vi.fn(async (path: string) => ({
  path,
  name: path,
  description: "",
  instructions: "",
  context: [],
  remote_repo: null,  session_count: 0,
  active: true,
  last_used_at: null,
}));
export const startProject = vi.fn(async (input: StartProjectInput): Promise<Project> => ({
  path: input.createDirectory ? `${input.directory}/${input.name}` : input.directory,
  name: input.name,
  description: input.description,
  instructions: "",
  context: [],
  remote_repo: null,  session_count: 0,
  active: true,
  last_used_at: null,
}));
export const updateProject = vi.fn(async (path: string, name: string, description: string, instructions: string, remoteRepo: string | null = null): Promise<Project> => ({
  path, name, description, instructions, context: [], remote_repo: remoteRepo, session_count: 0, active: true, last_used_at: null,
}));
export const deleteProject = vi.fn(async () => {});
export const addProjectContext = vi.fn(async (path: string, contextPaths: string[]): Promise<Project> => ({
  path, name: "Demo", description: "", instructions: "", remote_repo: null, session_count: 0, active: true, last_used_at: null,
  context: contextPaths.map((source) => ({ path: source, name: source.split("/").pop() ?? source, kind: "text" as const, size_bytes: 42 })),
}));
export const removeProjectContext = vi.fn(async (path: string): Promise<Project> => ({
  path, name: "Demo", description: "", instructions: "", context: [], remote_repo: null, session_count: 0, active: true, last_used_at: null,
}));
export const setActiveProject = vi.fn(async () => {});
export const onProjectOpen = listener("projectOpen");
export const takeLaunchSurface = vi.fn(async (): Promise<string | null> => null);
export const selectCloudModelForNewChats = vi.fn(async () => {});
export const getDefaultProjectLocation = vi.fn(async () => null as string | null);
export const setDefaultProjectLocation = vi.fn(async (path: string) => path);
export const pickFolder = vi.fn(async () => null as string | null);
export const pickProjectParent = vi.fn(async () => null as string | null);
export const pickProjectContext = vi.fn(async () => [] as string[]);
export const runTurn = vi.fn(async () => "Done.");
export const themeLocation = vi.fn(async () => null as string | null);
export const setThemeLocation = vi.fn(async () => {});
export const retryTurn = vi.fn(async () => "Done.");
export const deliverPending = vi.fn(async (): Promise<string | null> => null);
export const cancelTurn = vi.fn(async () => {});
export const cancelFleet = vi.fn(async () => true);
export const cancelAgent = vi.fn(async () => true);
export const configureOxenKey = vi.fn(async () => {});
export const onToken = listener("token");
export const onTool = listener("tool");
export const onCompression = listener("compression");
export const onRetry = listener("retry");
export const onQuestion = listener("question");
export const onTurnCompleted = listener("turnCompleted");
export const onTurnFailed = listener("turnFailed");
export const onTurnStarted = listener("turnStarted");
export const onInterjected = listener("interjected");
export const onFileDrop = listener("fileDrop");
export const pickAttachments = vi.fn(async () => [] as string[]);
export const stageDroppedFile = vi.fn(async (name: string, _bytes: Uint8Array) => `/ws/.oxen-harness/dropped/${name}`);
export const answerQuestion = vi.fn(async () => {});
export const onApprovalRequest = listener("approvalRequest");
export const onApproval = listener("approval");
export const answerApproval = vi.fn(async () => {});

// ---- permissions (Settings → Permissions) -----------------------------------
const emptyRules = { mode: null, allow: [], allow_exact: [], allow_tools: [], deny: [] };
export const getPermissions = vi.fn(async () => ({
  mode: "relaxed",
  global: { ...emptyRules },
  project: { ...emptyRules },
  project_path: "/tmp/proj",
}));
export const setPermissionMode = vi.fn(async () => {});
export const setChatPermissionMode = vi.fn(async (_session: string, mode: PermissionMode) => mode);
export const addPermissionRule = vi.fn(async () => {});
export const removePermissionRule = vi.fn(async () => {});

// ---- live preview ------------------------------------------------------------
export const onPreviewStatus = listener("previewStatus");
export const onPreviewConsole = listener("previewConsole");
export const previewAttach = vi.fn(async () => {});
export const previewDetach = vi.fn(async () => {});
export const previewReload = vi.fn(async () => {});
export const previewStop = vi.fn(async () => {});
export const previewOpenExternal = vi.fn(async () => {});
export const previewStatus = vi.fn(async () => null);
export const previewStatuses = vi.fn(async () => [] as unknown[]);
export const previewRestart = vi.fn(async () => {});
export const getPreviewPrefs = vi.fn(async () => ({ auto_verify: true }));
export const setPreviewAutoVerify = vi.fn(async () => {});

// ---- media generation --------------------------------------------------------
export const sampleMediaPrefs: MediaPrefs = {
  default_image_model: "black-forest-labs-flux-2-klein-4b",
  default_video_model: "bytedance-seedance-2-0-fast-text-to-video",
  output_dir: "generations",
  per_generation_usd: 0.25,
  per_run_usd: 1,
  hub_repo: null,
  commit_with_oxen: false,
};
export const listMedia = vi.fn(async (_root: string): Promise<MediaItem[]> => []);
export const cancelMedia = vi.fn(async (_id: string) => {});
export const deleteMedia = vi.fn(async (_root: string, _id: string) => {});
export const fsDownload = vi.fn(
  async (_root: string, path: string) => `/Users/me/Downloads/${path.split("/").pop()}`,
);
export const fsSaveDownload = vi.fn(
  async (name: string, _bytes: Uint8Array) => `/Users/me/Downloads/${name}`,
);
export const fsImportFile = vi.fn(
  async (_root: string, dir: string, name: string, _bytes: Uint8Array) => (dir ? `${dir}/${name}` : name),
);
export const getMediaPrefs = vi.fn(async (): Promise<MediaPrefs> => ({ ...sampleMediaPrefs }));
export const setMediaPrefs = vi.fn(async (_prefs: MediaPrefs) => {});
export const listMediaModels = vi.fn(async (_kind?: string, _refresh?: boolean): Promise<MediaModelSummary[]> => []);
export const sampleMediaDestination: MediaDestination = {
  repo: "me/playground",
  source: "hub_default",
  web_url: "https://hub.oxen.ai/me/playground",
};
export const mediaDestination = vi.fn(async (_root: string): Promise<MediaDestination> => ({ ...sampleMediaDestination }));
export const setMediaDestination = vi.fn(
  async (_root: string, repo: string | null): Promise<MediaDestination> =>
    repo
      ? { repo, source: "project", web_url: `https://hub.oxen.ai/${repo}` }
      : { ...sampleMediaDestination },
);
export const listMediaNamespaces = vi.fn(async (): Promise<MediaNamespace[]> => [
  { name: "me", kind: "user", role: null, can_create: true, repos: ["playground", "sketches"] },
  { name: "Studio", kind: "org", role: "editor", can_create: true, repos: ["shots"] },
  { name: "ox", kind: "shared", role: null, can_create: false, repos: ["playground"] },
]);
export const onMediaChanged = listener("mediaChanged");

// ---- local models and memory -------------------------------------------------
/** No local model running: the memory meter stays hidden. */
export const idleMemory: MemoryStatus = { system: null, processes: [], notice: null };
export const memoryStatus = vi.fn(async (): Promise<MemoryStatus> => idleMemory);
export const quitMemoryHog = vi.fn(async (_name: string): Promise<number> => 0);
export const sampleLocalMedia: LocalMediaStatus = {
  models: [
    {
      id: "local/iris-3b-turbo",
      display_name: "Iris-3B Turbo",
      developer: "Sperid Labs",
      license: "Apache-2.0",
      summary: "Fastest local model.",
      total_bytes: 8_472_370_864,
      missing_bytes: 0,
      installed: true,
      typical_secs: 21,
      takes_references: false,
    },
    {
      id: "local/flux-2-klein-4b",
      display_name: "FLUX.2 [klein] 4B",
      developer: "Black Forest Labs",
      license: "Apache-2.0",
      summary: "Edits reference images.",
      total_bytes: 5_125_780_750,
      missing_bytes: 5_125_780_750,
      installed: false,
      typical_secs: 37,
      takes_references: true,
    },
  ],
  engine_version: "master-959-d637cfb",
  store_path: "/Users/me/.oxen-harness/media/weights",
  disk_available_bytes: 20_000_000_000,
  error: null,
};
export const localMediaStatus = vi.fn(async (): Promise<LocalMediaStatus> => sampleLocalMedia);
export const pullLocalMedia = vi.fn(async (_id: string) => {});
export const cancelLocalMediaPull = vi.fn(async (_id: string) => {});
export const removeLocalMedia = vi.fn(async (_id: string) => 0);
export const onLocalMediaProgress = listener("localMediaProgress");
export const onMemoryNotice = listener("memoryNotice");

// ---- workspace files (Files tree + Editor dock) -------------------------------
export const fsListDir = vi.fn(
  async (_root: string, _path: string) => [] as { name: string; path: string; is_dir: boolean }[],
);
export const fsReadFile = vi.fn(async (_root: string, _path: string) => ({
  content: "",
  truncated: false,
  size: 0,
}));
export const fsCreateEntry = vi.fn(async (_root: string, _path: string, _isDir: boolean) => {});
export const fsRename = vi.fn(async (_root: string, path: string, name: string) => (path.includes("/") ? `${path.slice(0, path.lastIndexOf("/"))}/${name}` : name));
export const fsDuplicate = vi.fn(async (_root: string, path: string) => path.replace(/(\.[^./]+)?$/, "-2$1"));
export const fsTrash = vi.fn(async (_root: string, _path: string) => {});
export const fsReveal = vi.fn(async (_root: string, _path: string) => {});
export const fsAssetPath = vi.fn(async (root: string, path: string) => `${root}/${path}`);
export const fsWatch = vi.fn(async (_root: string) => {});
export const fsUnwatch = vi.fn(async (_root: string) => {});
export const gitStatus = vi.fn(
  async (_root: string) =>
    null as
      | null
      | {
          path: string;
          original_path: string | null;
          status: string;
          index: string;
          worktree: string;
        }[],
);
export const gitDiff = vi.fn(async (_root: string, _path: string) => ({
  content: "",
  truncated: false,
}));
export const onFsChanged = listener("fsChanged");

// ---- link browser ------------------------------------------------------------
export const onBrowserOpen = listener("browserOpen");
export const browserAttach = vi.fn(async () => {});
export const browserDetach = vi.fn(async () => {});
export const browserClose = vi.fn(async () => {});
export const browserReload = vi.fn(async () => {});
export const openExternal = vi.fn(async () => {});
export const sampleUpdate: UpdateStatus = {
  current: "0.0.7",
  latest: "0.0.7",
  available: false,
  release_url: "https://github.com/gschoeni/Oxen-Harness/releases/tag/app-v0.0.7",
  notes: null,
  published_at: "2026-10-14T17:42:58Z",
  installable: true,
  checked_at: 0,
};
export const checkForUpdate = vi.fn(async (_force: boolean): Promise<UpdateStatus> => ({ ...sampleUpdate }));
export const installUpdate = vi.fn(async () => {});

export const getConnection = vi.fn(async () => sampleConnection);
export const sampleTopUpUrl = "https://www.oxen.ai/me/settings/billing";
export const getTopUpUrl = vi.fn(async (): Promise<string | null> => sampleTopUpUrl);
export const setConnection = vi.fn(async () => ({ ...sampleSession, session_id: "reconnected" }));
export const configureBraveKey = vi.fn(async () => {});

export const installedLocalModels = vi.fn(async () => sampleInstalled);
export const detectHardware = vi.fn(async () => sampleHardware);
export const runtimeStatus = vi.fn(async () => sampleRuntime);
export const installRuntime = vi.fn(async () => {});
export const listModelCatalog = vi.fn(async (): Promise<CatalogModel[]> => []);
export const resolveHfModel = vi.fn((_input: string): Promise<CatalogModel> => {
  throw new Error("not mocked");
});
export const searchHfModels = vi.fn(async (): Promise<HfHit[]> => []);
export const hfTokenPresent = vi.fn(async () => false);
export const setHfToken = vi.fn(async () => {});
export const downloadModel = vi.fn(async () => {});
export const cancelDownload = vi.fn(async () => {});
export const removeModel = vi.fn(async () => {});
export const useLocalModel = vi.fn(async () => ({ ...sampleSession, session_id: "local-session" }));
export const onModelProgress = listener("modelProgress");
export const onRuntimeInstall = listener("runtimeInstall");
export const onLocalStatus = listener("localStatus");

// ---- cloud models ----------------------------------------------------------
export const listCloudModels = vi.fn(async () => sampleCloudModels);
export const refreshCloudModels = vi.fn(async () => sampleCloudModels);
export const addCloudModel = vi.fn(async () => sampleCloudModels);
export const removeCloudModel = vi.fn(async () => sampleCloudModels);
export const searchOxenModels = vi.fn(async () => sampleOxenHits);
/** Like the backend: the named chat (default: the current one) comes back on
 *  the new model. */
const swapModel = async (model: string, session?: string) => ({
  ...sampleSession,
  model,
  session_id: session ?? sampleSession.session_id,
});
export const setModel = vi.fn(swapModel);
export const setLocalModel = vi.fn(async (session: string, id: string) => swapModel(id, session));
/** Like the backend: the named chat comes back on the tier. */
const swapTier = async (session: string, tier: string | null) => ({
  ...sampleSession,
  session_id: session,
  service_tier: tier,
  service_tiers: ["ultrafast"],
});
export const setServiceTier = vi.fn(swapTier);

// Combos: named sets of stage models.
export const sampleCombo: ComboEntry = {
  name: "frugal",
  steps: ["plan", "implement", "review"],
  scope: "user",
  stages: [
    { stage: "plan", model: "planner" },
    { stage: "implement", model: "coder" },
    { stage: "review", model: "finder" },
  ],
};
/** A chat on `sampleCombo`, at `stage`: what the backend reports. */
export const comboInfo = (stage: ComboStage = "implement"): ComboInfo => ({
  name: "frugal",
  saved: true,
  stage,
  seats: [
    { stage: "plan", model: "planner", own: true },
    { stage: "implement", model: "coder", own: true },
    { stage: "review", model: "finder", own: true },
    { stage: "verify", model: "finder", own: false },
    { stage: "fix", model: "coder", own: false },
  ],
});
const modelAt = (stage: ComboStage) =>
  comboInfo().seats.find((s) => s.stage === stage)?.model ?? "coder";
const onCombo = async (session: string, name: string | null) => ({
  ...sampleSession,
  session_id: session,
  model: name ? "coder" : sampleSession.model,
  combo: name ? { ...comboInfo(), name } : null,
});
const atStage = async (session: string, stage: ComboStage) => ({
  ...sampleSession,
  session_id: session,
  model: modelAt(stage),
  combo: comboInfo(stage),
});
const planMode = async (session: string, on: boolean) => ({
  ...sampleSession,
  session_id: session,
  plan_mode: on,
});
export const listCombos = vi.fn(async (_session: string): Promise<ComboEntry[]> => []);
export const saveCombo = vi.fn(
  async (_session: string, combo: Combo, scope: "user" | "project" = "user"): Promise<ComboEntry[]> => [
    { ...combo, scope },
  ],
);
const updateCombo = async (session: string, previous: ComboEntry, combo: Combo): Promise<[ComboEntry[], SessionInfo]> =>
  [[{ ...combo, scope: previous.scope }], await onCombo(session, combo.name)];
export const updateSessionCombo = vi.fn(updateCombo);
export const deleteCombo = vi.fn(async (_session: string, _name: string): Promise<ComboEntry[]> => []);
export const setSessionCombo = vi.fn(onCombo);
export const setSessionStage = vi.fn(atStage);
export const setPlanMode = vi.fn(planMode);
export const pendingPlan = vi.fn(async (_session: string): Promise<{ path: string; text: string } | null> => null);
export const approvePlan = vi.fn(
  async (_session: string, path?: string, _text?: string): Promise<ApprovedPlan> => ({
    path: path ?? ".oxen-harness/plans/plan.md",
    prompt: "<approved-plan>run it</approved-plan>",
  }),
);
const emptyUsage = async (by: string): Promise<UsageReport> => ({
  by,
  rows: [],
  total: {
    key: "",
    models: [],
    calls: 0,
    prompt_tokens: 0,
    cached_prompt_tokens: 0,
    completion_tokens: 0,
    usd: 0,
    complete: true,
    unpriced_models: [],
  },
});
export const usageReport = vi.fn(emptyUsage);
export const onStageChanged = listener("stageChanged");
export const onPlanMode = listener("planMode");
export const onPlanReady = listener("planReady");

// The study game + the model roles it shares a settings section with.
export const sampleStudyProfile: StudyProfile = {
  project: "demo-1234abcd",
  workspace: "/demo",
  understanding: 12,
  level: 2,
  answered: 3,
  territories: [{ id: "src", name: "src", mastery: 0.35, answered: 3, correct: 2, faded: 0 }],
};
export const studyProfile = vi.fn(async (_session: string) => sampleStudyProfile);
export const studyBatch = vi.fn(async (_session: string, _request: StudyBatchRequest): Promise<StudyBatch> => ({
  mode: "expedition",
  questions: [],
  territory: "src",
  tokens_used: 0,
  model: "",
}));
export const studyAnswer = vi.fn(async (_session: string, _request: StudyAnswerRequest): Promise<StudyAnswerResult> => ({
  grade: { verdict: "full", feedback: "Right.", correct_answer: "", explanation: "" },
  profile: sampleStudyProfile,
  tokens_used: 0,
}));
export const studyFlag = vi.fn(async (_session: string, _questionId: string) => sampleStudyProfile);
export const getModelRoles = vi.fn(async (): Promise<ModelRoles> => ({ study: null, smol: null, summary: null }));
export const setModelRole = vi.fn(async (role: ModelRole, model: string | null): Promise<ModelRoles> => ({
  study: null,
  smol: null,
  summary: null,
  [role]: model,
}));

export const runCodeReview = vi.fn(async (): Promise<CodeReviewRunResult> => ({
  status: "ok",
  user: "Run a code review of the uncommitted changes in this workspace.",
  assistant: "## Code review: no findings\n\nNothing qualifying survived verification.",
  findings: 0,
  tokens_used: 4200,
}));

export const listThemes = vi.fn(async () => sampleThemes);
export const activeTheme = vi.fn(async () => sampleTheme);
export const useTheme = vi.fn(async () => sampleTheme);
export const importTheme = vi.fn(async () => sampleTheme);
export const exportTheme = vi.fn(async () => "name = \"Oregon Trail\"");
export const removeTheme = vi.fn(async () => {});
export const newTheme = vi.fn(async () => sampleTheme);

/** Restore default implementations + clear call history and event subscribers. */
export function resetIpc() {
  agentPatch.mockReset().mockResolvedValue("");
  applyAgentPatch.mockReset().mockResolvedValue(undefined);
  followUpAgent.mockReset().mockResolvedValue("done");
  for (const k of Object.keys(handlers)) delete handlers[k];
  manageMemory.mockReset().mockResolvedValue("Saved.");
  memoryInbox.mockReset().mockResolvedValue({ available: [], saved: [], warnings: [] });
  memoryDestination.mockReset();
  adviseMemories.mockReset();
  reviewMemories.mockReset().mockResolvedValue(undefined);
  sessionInfo.mockReset().mockResolvedValue(sampleSession);
  listSessions.mockReset().mockResolvedValue([]);
  listAgents.mockReset().mockResolvedValue([]);
  interjectAgent.mockReset().mockResolvedValue(true);
  interject.mockReset().mockResolvedValue(false);
  retractInterjections.mockReset().mockResolvedValue([]);
  listTasks.mockReset().mockResolvedValue([]);
  takeLaunchSurface.mockReset().mockResolvedValue(null);
  killBackgroundTask.mockReset().mockResolvedValue("killed");
  newSession.mockReset().mockResolvedValue({ ...sampleSession, session_id: "new-session-id" });
  resumeSession.mockReset().mockResolvedValue(emptyView);
  deleteSession.mockReset().mockResolvedValue(undefined);
  listProjects.mockReset().mockResolvedValue([]);
  openProject.mockReset().mockImplementation(async (path: string) => ({
    path,
    name: path,
    description: "",
    instructions: "",
    context: [],
    remote_repo: null,    session_count: 0,
    active: true,
    last_used_at: null,
  }));
  startProject.mockReset().mockImplementation(async (input: StartProjectInput): Promise<Project> => ({
    path: input.createDirectory ? `${input.directory}/${input.name}` : input.directory,
    name: input.name,
    description: input.description,
    instructions: "",
    context: [],
    remote_repo: null,    session_count: 0,
    active: true,
    last_used_at: null,
  }));
  updateProject.mockReset().mockImplementation(async (path: string, name: string, description: string, instructions: string, remoteRepo: string | null = null): Promise<Project> => ({
    path, name, description, instructions, context: [], remote_repo: remoteRepo, session_count: 0, active: true, last_used_at: null,
  }));
  deleteProject.mockReset().mockResolvedValue(undefined);
  addProjectContext.mockReset().mockImplementation(async (path: string, contextPaths: string[]): Promise<Project> => ({
    path, name: "Demo", description: "", instructions: "", remote_repo: null, session_count: 0, active: true, last_used_at: null,
    context: contextPaths.map((source) => ({ path: source, name: source.split("/").pop() ?? source, kind: "text" as const, size_bytes: 42 })),
  }));
  removeProjectContext.mockReset().mockImplementation(async (path: string): Promise<Project> => ({
    path, name: "Demo", description: "", instructions: "", context: [], remote_repo: null, session_count: 0, active: true, last_used_at: null,
  }));
  setActiveProject.mockReset().mockResolvedValue(undefined);
  selectCloudModelForNewChats.mockReset().mockResolvedValue(undefined);
  threadsSnapshot.mockReset().mockResolvedValue({ ...emptyThreads });
  sessionFinish.mockReset().mockResolvedValue(Math.floor(Date.now() / 1000));
  sessionReopen.mockReset().mockResolvedValue(undefined);
  sessionMarkSeen.mockReset().mockResolvedValue(Math.floor(Date.now() / 1000));
  renameSession.mockReset().mockResolvedValue(undefined);
  rewindPoints.mockReset().mockResolvedValue([]);
  rewindPlan.mockReset().mockResolvedValue({ changes: [] });
  rewindSession.mockReset().mockResolvedValue({
    view: { info: { ...sampleSession, session_id: "fork" }, messages: [], running: false },
    restored: [],
    undo_token: null,
  });
  undoRewind.mockReset().mockResolvedValue([]);
  getDefaultProjectLocation.mockReset().mockResolvedValue(null);
  setDefaultProjectLocation.mockReset().mockImplementation(async (path: string) => path);
  pickFolder.mockReset().mockResolvedValue(null);
  pickProjectParent.mockReset().mockResolvedValue(null);
  pickProjectContext.mockReset().mockResolvedValue([]);
  runTurn.mockReset().mockResolvedValue("Done.");
  themeLocation.mockReset().mockResolvedValue(null);
  setThemeLocation.mockReset().mockResolvedValue(undefined);
  retryTurn.mockReset().mockResolvedValue("Done.");
  deliverPending.mockReset().mockResolvedValue(null);
  cancelTurn.mockReset().mockResolvedValue(undefined);
  cancelFleet.mockReset().mockResolvedValue(true);
  cancelAgent.mockReset().mockResolvedValue(true);
  configureOxenKey.mockReset().mockResolvedValue(undefined);
  pickAttachments.mockReset().mockResolvedValue([]);
  stageDroppedFile.mockReset().mockImplementation(async (name: string) => `/ws/.oxen-harness/dropped/${name}`);
  answerQuestion.mockReset().mockResolvedValue(undefined);
  answerApproval.mockReset().mockResolvedValue(undefined);
  setPermissionMode.mockReset().mockResolvedValue(undefined);
  setChatPermissionMode
    .mockReset()
    .mockImplementation(async (_session: string, mode: PermissionMode) => mode);
  addPermissionRule.mockReset().mockResolvedValue(undefined);
  removePermissionRule.mockReset().mockResolvedValue(undefined);
  getPermissions.mockReset().mockResolvedValue({
    mode: "relaxed",
    global: { mode: null, allow: [], allow_exact: [], allow_tools: [], deny: [] },
    project: { mode: null, allow: [], allow_exact: [], allow_tools: [], deny: [] },
    project_path: "/tmp/proj",
  });
  previewAttach.mockReset().mockResolvedValue(undefined);
  previewDetach.mockReset().mockResolvedValue(undefined);
  previewReload.mockReset().mockResolvedValue(undefined);
  previewStop.mockReset().mockResolvedValue(undefined);
  previewOpenExternal.mockReset().mockResolvedValue(undefined);
  previewStatus.mockReset().mockResolvedValue(null);
  previewStatuses.mockReset().mockResolvedValue([]);
  previewRestart.mockReset().mockResolvedValue(undefined);
  getPreviewPrefs.mockReset().mockResolvedValue({ auto_verify: true });
  setPreviewAutoVerify.mockReset().mockResolvedValue(undefined);
  listMedia.mockReset().mockResolvedValue([]);
  cancelMedia.mockReset().mockResolvedValue(undefined);
  deleteMedia.mockReset().mockResolvedValue(undefined);
  fsDownload
    .mockReset()
    .mockImplementation(async (_root: string, path: string) => `/Users/me/Downloads/${path.split("/").pop()}`);
  fsSaveDownload
    .mockReset()
    .mockImplementation(async (name: string, _bytes: Uint8Array) => `/Users/me/Downloads/${name}`);
  fsImportFile
    .mockReset()
    .mockImplementation(async (_root: string, dir: string, name: string) => (dir ? `${dir}/${name}` : name));
  getMediaPrefs.mockReset().mockResolvedValue({ ...sampleMediaPrefs });
  setMediaPrefs.mockReset().mockResolvedValue(undefined);
  listMediaModels.mockReset().mockResolvedValue([]);
  memoryStatus.mockReset().mockResolvedValue(idleMemory);
  quitMemoryHog.mockReset().mockResolvedValue(0);
  localMediaStatus.mockReset().mockResolvedValue(sampleLocalMedia);
  pullLocalMedia.mockReset().mockResolvedValue(undefined);
  cancelLocalMediaPull.mockReset().mockResolvedValue(undefined);
  removeLocalMedia.mockReset().mockResolvedValue(0);
  mediaDestination.mockClear();
  setMediaDestination.mockClear();
  listMediaNamespaces.mockClear();
  fsListDir.mockReset().mockResolvedValue([]);
  fsReadFile.mockReset().mockResolvedValue({ content: "", truncated: false, size: 0 });
  fsCreateEntry.mockReset().mockResolvedValue(undefined);
  fsRename.mockReset().mockImplementation(async (_root: string, path: string, name: string) => (path.includes("/") ? `${path.slice(0, path.lastIndexOf("/"))}/${name}` : name));
  fsDuplicate.mockReset().mockImplementation(async (_root: string, path: string) => path.replace(/(\.[^./]+)?$/, "-2$1"));
  fsTrash.mockReset().mockResolvedValue(undefined);
  fsReveal.mockReset().mockResolvedValue(undefined);
  fsAssetPath.mockReset().mockImplementation(async (root: string, path: string) => `${root}/${path}`);
  gitStatus.mockReset().mockResolvedValue(null);
  gitDiff.mockReset().mockResolvedValue({ content: "", truncated: false });
  browserAttach.mockReset().mockResolvedValue(undefined);
  browserDetach.mockReset().mockResolvedValue(undefined);
  browserClose.mockReset().mockResolvedValue(undefined);
  browserReload.mockReset().mockResolvedValue(undefined);
  openExternal.mockReset().mockResolvedValue(undefined);
  checkForUpdate.mockReset().mockImplementation(async () => ({ ...sampleUpdate }));
  installUpdate.mockReset().mockResolvedValue(undefined);
  getConnection.mockReset().mockResolvedValue(sampleConnection);
  getTopUpUrl.mockReset().mockResolvedValue(sampleTopUpUrl);
  setConnection.mockReset().mockResolvedValue({ ...sampleSession, session_id: "reconnected" });
  configureBraveKey.mockReset().mockResolvedValue(undefined);
  installedLocalModels.mockReset().mockResolvedValue(sampleInstalled);
  detectHardware.mockReset().mockResolvedValue(sampleHardware);
  runtimeStatus.mockReset().mockResolvedValue(sampleRuntime);
  installRuntime.mockReset().mockResolvedValue(undefined);
  listModelCatalog.mockReset().mockResolvedValue([]);
  searchHfModels.mockReset().mockResolvedValue([]);
  hfTokenPresent.mockReset().mockResolvedValue(false);
  setHfToken.mockReset().mockResolvedValue(undefined);
  downloadModel.mockReset().mockResolvedValue(undefined);
  cancelDownload.mockReset().mockResolvedValue(undefined);
  removeModel.mockReset().mockResolvedValue(undefined);
  useLocalModel.mockReset().mockResolvedValue({ ...sampleSession, session_id: "local-session" });
  listCloudModels.mockReset().mockResolvedValue(sampleCloudModels);
  refreshCloudModels.mockReset().mockResolvedValue(sampleCloudModels);
  addCloudModel.mockReset().mockResolvedValue(sampleCloudModels);
  removeCloudModel.mockReset().mockResolvedValue(sampleCloudModels);
  searchOxenModels.mockReset().mockResolvedValue(sampleOxenHits);
  setModel.mockReset().mockImplementation(swapModel);
  setLocalModel.mockReset().mockImplementation(async (session: string, id: string) => swapModel(id, session));
  setServiceTier.mockReset().mockImplementation(swapTier);
  listCombos.mockReset().mockResolvedValue([]);
  saveCombo
    .mockReset()
    .mockImplementation(async (_session, combo, scope = "user") => [{ ...combo, scope }]);
  updateSessionCombo.mockReset().mockImplementation(updateCombo);
  deleteCombo.mockReset().mockResolvedValue([]);
  setSessionCombo.mockReset().mockImplementation(onCombo);
  setSessionStage.mockReset().mockImplementation(atStage);
  setPlanMode.mockReset().mockImplementation(planMode);
  pendingPlan.mockReset().mockResolvedValue(null);
  approvePlan.mockReset().mockImplementation(async (_session, path) => ({
    path: path ?? ".oxen-harness/plans/plan.md",
    prompt: "<approved-plan>run it</approved-plan>",
  }));
  usageReport.mockReset().mockImplementation(emptyUsage);
  listThemes.mockReset().mockResolvedValue(sampleThemes);
  activeTheme.mockReset().mockResolvedValue(sampleTheme);
  useTheme.mockReset().mockResolvedValue(sampleTheme);
  importTheme.mockReset().mockResolvedValue(sampleTheme);
  exportTheme.mockReset().mockResolvedValue('name = "Oregon Trail"');
  removeTheme.mockReset().mockResolvedValue(undefined);
  newTheme.mockReset().mockResolvedValue(sampleTheme);
  totalTokensUsed.mockReset().mockResolvedValue(0);
  totalCostUsd.mockReset().mockResolvedValue(null);
  sessionTreeUsage.mockReset().mockResolvedValue(null);
  modelUsageBreakdown.mockReset().mockResolvedValue({
    rows: [], total_cost_usd: 0, prompt_tokens: 0, completion_tokens: 0, has_unpriced_usage: false,
  });
  dailyUsage.mockReset().mockResolvedValue([]);
  sessionMessages.mockReset().mockResolvedValue([]);
  sessionStages.mockReset().mockResolvedValue([]);
  toolDefinitions.mockReset().mockResolvedValue([]);
  listTools.mockReset().mockResolvedValue([]);
  setToolEnabled.mockReset().mockResolvedValue(undefined);
  setToolDescription.mockReset().mockResolvedValue(undefined);
  getCompressionMode.mockReset().mockResolvedValue("off");
  setCompressionMode
    .mockReset()
    .mockImplementation(async (mode: CompressionMode) => ({ ...sampleSession, compression_mode: mode }));
  totalTokensSaved.mockReset().mockResolvedValue(0);
  addCustomTool.mockReset().mockResolvedValue(undefined);
  removeCustomTool.mockReset().mockResolvedValue(undefined);
  listSkills.mockReset().mockResolvedValue([]);
  listRules
    .mockReset()
    .mockResolvedValue({ user: [], project: [], project_path: ".oxen-harness/rules.json" });
  saveRules.mockReset().mockResolvedValue(undefined);
  listRuleSuggestions.mockClear();
  createSkill.mockReset().mockResolvedValue(undefined);
  renameSkill.mockReset().mockResolvedValue(undefined);
  saveSkill.mockReset().mockResolvedValue(undefined);
  deleteSkill.mockReset().mockResolvedValue(undefined);
  exportSkill.mockReset().mockResolvedValue(undefined);
  importSkill.mockReset().mockResolvedValue("");
  pickSkillExportPath.mockReset().mockResolvedValue(null);
  pickSkillFile.mockReset().mockResolvedValue(null);
  setSkillEnabled.mockReset().mockResolvedValue(undefined);
  attachmentPath.mockReset().mockImplementation(async (path: string) => (path.startsWith("/") ? path : `/ws/${path}`));
  studyProfile.mockReset().mockResolvedValue(sampleStudyProfile);
  studyBatch.mockReset().mockResolvedValue({ mode: "expedition", questions: [], territory: "src", tokens_used: 0, model: "" });
  studyAnswer.mockReset().mockResolvedValue({
    grade: { verdict: "full", feedback: "Right.", correct_answer: "", explanation: "" },
    profile: sampleStudyProfile,
    tokens_used: 0,
  });
  studyFlag.mockReset().mockResolvedValue(sampleStudyProfile);
  getModelRoles.mockReset().mockResolvedValue({ study: null, smol: null, summary: null });
  setModelRole.mockReset().mockImplementation(async (role: ModelRole, model: string | null) => ({ study: null, smol: null, summary: null, [role]: model }));
  runCodeReview.mockReset().mockResolvedValue({
    status: "ok",
    user: "Run a code review of the uncommitted changes in this workspace.",
    assistant: "## Code review: no findings\n\nNothing qualifying survived verification.",
    findings: 0,
    tokens_used: 4200,
  });
  [
    onMemoriesUsed,
    onToken,
    onTool,
    onCompression,
    onRetry,
    onQuestion,
    onTurnCompleted,
    onTurnFailed,
    onTurnStarted,
    onInterjected,
    onApprovalRequest,
    onApproval,
    onFileDrop,
    onModelProgress,
    onRuntimeInstall,
    onLocalStatus,
    onLocalMediaProgress,
    onMemoryNotice,
    onPreviewStatus,
    onPreviewConsole,
    onBrowserOpen,
    onProjectOpen,
  ].forEach((fn) => fn.mockClear());
}

export const agentPatch = vi.fn().mockResolvedValue("");
export const followUpAgent = vi.fn().mockResolvedValue("Done");
export const applyAgentPatch = vi.fn().mockResolvedValue(undefined);

export const onViewOpen = vi.fn(async (_handler: unknown) => () => {});
export const workbenchRequest = vi.fn(async (_session: string, action: string, payload: Record<string, unknown> = {}): Promise<unknown> => {
  if (action === "read") { const body = await fsReadFile(sampleSession.workspace, String(payload.path)); return {path:payload.path,content:body.content,revision:body.content}; }
  if (action === "save") { return {path:payload.path,content:payload.content,revision:payload.content}; }
  if (action === "list") return {views:[],nodes:[]};
  if (action === "models") return [];
  return null;
});

export const viewPackagesRequest = vi.fn(async()=>[]);
export const viewPackageMount = vi.fn(async()=>"test-view");
export const viewPackageMove = vi.fn(async()=>{});
export const viewPackageClose = vi.fn(async()=>{});

export const onViewContext = vi.fn(async (_handler:unknown)=>()=>{});
