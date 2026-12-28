import { useEffect, useState, type CSSProperties } from "react";
import { Bot } from "lucide-react";
import { TitleBar } from "./TitleBar";
import { Chat } from "./features/chat/Chat";
import { DockColumn, useActiveDock, useDockShortcuts } from "./features/docks/DockColumn";
import { docksOnSide, useAvailableDocks, useDockCollapsed } from "./features/docks/docks";
import { planColumns, type ColumnPlan, type LayoutPlan } from "./features/docks/layout";
import { Settings } from "./features/settings/Settings";
import { HomePage } from "./features/home/HomePage";
import { InspectorDrawer } from "./features/inspector/Inspector";
import { HistoryModal } from "./features/history/HistoryModal";
import { RewindModal } from "./features/history/RewindModal";
import { useChatTabShortcuts } from "./features/tabs/shortcuts";
import { activeTheme, fsUnwatch, fsWatch } from "./lib/ipc";
import { useStore } from "./lib/store";
import { useWorkbenchRegistration } from "./features/workbench/useWorkbenchRegistration";
import "./app.css";

export default function App() {
  const applyTheme = useStore((s) => s.applyTheme);
  const loadSession = useStore((s) => s.loadSession);
  const refreshHistory = useStore((s) => s.refreshHistory);
  const pruneTabs = useStore((s) => s.pruneTabs);
  const refreshTotalTokens = useStore((s) => s.refreshTotalTokens);
  const refreshCloudModels = useStore((s) => s.refreshCloudModels);
  const settingsOpen = useStore((s) => s.settingsOpen);
  const homeOpen = useStore((s) => s.homeOpen);
  const historyOpen = useStore((s) => s.historyOpen);
  const historyError = useStore((s) => s.historyError);
  const rewindFor = useStore((s) => s.rewindFor);
  const sessionId = useStore((s) => s.session?.session_id);
  const workspace = useStore((s) => s.session?.workspace ?? null);
  const syncPreview = useStore((s) => s.syncPreview);
  const refreshKeyStatus = useStore((s) => s.refreshKeyStatus);

  // The layout is whatever the dock registry says: each side is a column of
  // however many docks currently have content (tabbed), independently sized
  // and collapsible. Adding a panel is a registry entry — see docks.tsx.
  // The solver keeps every column on screen when the window shrinks.
  const chatHidden = useStore((s) => !!s.dockCollapsed.chat);
  const layout = useLayoutPlan(chatHidden);
  useDockShortcuts();
  useChatTabShortcuts();
  useWorkbenchRegistration();

  // Servers outlive agent eviction. Refresh their status without opening a
  // panel merely because the user switched conversations.
  useEffect(() => {
    if (sessionId) syncPreview(sessionId).catch(() => {});
  }, [sessionId, syncPreview]);

  // Learn whether a key is set before the first message, not from its 401.
  // Re-read on a new chat and when Settings closes, where a key can be saved.
  useEffect(() => {
    if (!settingsOpen) void refreshKeyStatus();
  }, [sessionId, settingsOpen, refreshKeyStatus]);

  // Watch the current workspace natively so the Files tree and open editor
  // views refresh when any process touches files on disk (batches arrive as
  // fs://changed → store.fsChange).
  useEffect(() => {
    if (!workspace) return;
    fsWatch(workspace).catch(() => {});
    return () => void fsUnwatch(workspace).catch(() => {});
  }, [workspace]);

  // Load the active theme, current session, and history once at startup.
  // The tab strip restores from the last run, then sheds any tab whose chat
  // the history doesn't know — once both have landed, so the visible chat is
  // never mistaken for a stale one. A history that failed to load proves
  // nothing, so the tabs stay until a load that does.
  useEffect(() => {
    activeTheme().then(applyTheme).catch(() => {});
    Promise.all([loadSession().catch(() => {}), refreshHistory()]).then(([, loaded]) => {
      if (loaded) pruneTabs();
    });
    refreshTotalTokens();
    refreshCloudModels();
  }, [applyTheme, loadSession, refreshHistory, pruneTabs, refreshTotalTokens, refreshCloudModels]);

  // Agent event subscriptions (tokens, tools, usage, canvas, questions) are set
  // up once in `startAgentEventBridge` (see main.tsx) — outside React's lifecycle
  // so StrictMode can't register duplicate listeners.

  return (
    <div
      className="app"
      style={
        {
          "--dock-left-w": columnPx(layout.left),
          "--dock-right-w": columnPx(layout.right),
        } as CSSProperties
      }
    >
      <TitleBar />
      <div
        className={`app-columns${chatHidden ? " chat-hidden" : ""}`}
        style={chatHidden ? { gridTemplateColumns: hiddenChatTracks(layout) } : undefined}
      >
        <DockColumn side="left" forceRail={!!layout.left?.railed} />
        {/* Hidden, the chat stays mounted (display: none) so its draft and
            scroll position survive being switched back on. */}
        {layout.chatRailed ? <ChatRail /> : <Chat />}
        <DockColumn side="right" forceRail={!!layout.right?.railed} />
      </div>
      {/* Order is load-bearing: both are full-window takeovers in the same
          stacking band (`--z-overlay`), so whichever renders last paints on
          top. Settings opens *over* Home — it's reachable from there —
          and closing it returns to whatever it covered. */}
      {homeOpen && <HomePage />}
      {settingsOpen && <Settings />}
      {historyOpen && <HistoryModal />}
      {rewindFor && <RewindModal chat={rewindFor} />}
      <InspectorDrawer />
      {historyError && (
        <p className="history-error" role="alert">
          Couldn’t load your chats: {historyError}
        </p>
      )}
    </div>
  );
}

const columnPx = (column: ColumnPlan | null) => (column ? `${column.width}px` : "0px");

/** With the chat hidden the right column fills the window (or the left,
 *  when it's the only one showing). */
function hiddenChatTracks(layout: LayoutPlan): string {
  const fill = "minmax(0, 1fr)";
  if (layout.right) return `${columnPx(layout.left)} 0px ${fill}`;
  return `${layout.left ? fill : "0px"} 0px 0px`;
}

/** The fitted layout for the current window: each side's effective width and
 *  whether it (or, in the terminal squeeze, the chat itself) renders as a
 *  rail. Derived, never persisted — widening the window restores what the
 *  user had. */
function useLayoutPlan(chatHidden: boolean): LayoutPlan {
  const windowWidth = useWindowWidth();
  const state = {
    left: useSideInput("left"),
    right: useSideInput("right"),
  };
  return planColumns(windowWidth, state.left, state.right, chatHidden);
}

function useSideInput(side: "left" | "right") {
  const available = useAvailableDocks(side).length > 0;
  const active = useActiveDock(side);
  const collapsed = useDockCollapsed(side);
  const width = useStore((s) => s.dockWidths[side]);
  // Fall back to the widest default among this side's docks, so a new dock
  // gets a sensible size before the user ever drags it.
  const fallback = Math.max(...docksOnSide(side).map((d) => d.defaultWidth));
  return {
    available,
    collapsed,
    desired: width ?? fallback,
    min: active?.minWidth ?? 240,
  };
}

function useWindowWidth(): number {
  const [width, setWidth] = useState(window.innerWidth);
  useEffect(() => {
    const measure = () => setWidth(window.innerWidth);
    window.addEventListener("resize", measure);
    return () => window.removeEventListener("resize", measure);
  }, []);
  return width;
}

/** The chat squeezed to its bar: one button that reclaims the space by
 *  hiding both dock columns. The agent is never lost. */
function ChatRail() {
  const setDockCollapsed = useStore((s) => s.setDockCollapsed);
  return (
    <main className="chat chat-collapsed">
      <button
        className="dock-rail-btn"
        title="Show the agent"
        aria-label="Show the agent"
        onClick={() => {
          setDockCollapsed("left", true);
          setDockCollapsed("right", true);
        }}
      >
        <Bot size={18} />
      </button>
    </main>
  );
}
