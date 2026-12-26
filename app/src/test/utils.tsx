// Test helpers. Imported by test files (after their `vi.mock` of lib/ipc) so the
// store reset here touches the same store instance bound to the mocked IPC.
import { initFeatureFlags, type FeatureFlags } from "../lib/features";
import { useStore } from "../lib/store";
import { useUpdate } from "../features/update/update";
import { resetUiState } from "../lib/uiState";
import { loadFeatureFlags, resetIpc } from "./ipcMock";

/** Reset IPC mocks, UI prefs, localStorage, and the global store to a clean slate. */
export function resetAll() {
  // Streamed tokens buffer outside the store; a burst left pending by one
  // test must not land in the next test's threads.
  useStore.getState().flushTokens();
  // Drops the repository picker's in-flight listing and request tickets.
  useStore.getState().resetHubIdentity();
  resetIpc();
  resetUiState();
  useUpdate.setState({ status: null, checking: false, installing: false, error: null });
  localStorage.clear();
  useStore.setState({
    theme: null,
    heroGame: null,
    keyStatus: null,
    session: null,
    lineups: [],
    lineupsError: null,
    plans: {},
    sessions: [],
    historyError: null,
    projects: [],
    homeOpen: true,
    projectHomePath: null,
    threadsSnapshot: null,
    infos: {},
    threads: {},
    downloads: {},
    downloadsRev: 0,
    speed: {},
    compression: {},
    compactions: {},
    runStatus: {},
    fleets: {},
    agentView: {},
    codeReview: {},
    queues: {},
    canvases: {},
    activeCanvas: {},
    canvasWriting: {},
    media: {},
    mediaUploads: {},
    mediaPrefs: null,
    mediaFocus: null,
    mediaDestinations: {},
    mediaDestinationErrors: {},
    mediaNamespaces: null,
    pendingAttachments: [],
    previews: {},
    previewClosed: {},
    previewErrors: {},
    rightTab: {},
    workContexts: {},
    browserUrl: null,
    leftTab: null,
    chatTabs: {},
    historyOpen: false,
    filesReveal: null,
    editorTabs: {},
    fsChange: null,
    snippets: {},
    gitStates: {},
    editorWrap: false,
    settingsOpen: false,
    settingsPage: "connection",
    memoryFocus: [],
    question: null,
    approvals: {},
  });
}

/** Boot the release flags as the host would report them; any left out are off.
 *  Flags outlive `resetAll`, so a file that turns one on resets it per test. */
export async function setFeatureFlags(on: Partial<FeatureFlags> = {}) {
  loadFeatureFlags.mockResolvedValueOnce({
    workbench_customization: false,
    workflows: false,
    advanced_settings: false,
    ...on,
  });
  await initFeatureFlags();
}
