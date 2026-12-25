import { useEffect, useState } from "react";
import { useConversationSync } from "@/lib/useConversationSync";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Transcript } from "@/components/Transcript";
import { VoiceButton } from "@/components/VoiceButton";
import { VoiceVisualizer } from "@/components/VoiceVisualizer";
import { Composer } from "@/components/Composer";
import { PartnerModeSwitch } from "@/components/PartnerModeSwitch";
import { ProjectSwitcher } from "@/components/ProjectSwitcher";
import { StatusBar } from "@/components/StatusBar";
import { SettingsPanel } from "@/components/SettingsPanel";
import { SafetyPanel } from "@/components/SafetyPanel";
import { ModelSetupPanel } from "@/components/ModelSetupPanel";
import { AboutDialog } from "@/components/AboutDialog";
import { HistoryPanel } from "@/components/HistoryPanel";
import { Onboarding } from "@/components/Onboarding";
import { useSettingsStore } from "@/store/settingsStore";
import { useReadinessStore } from "@/store/readinessStore";
import { ToolApprovalCard } from "@/components/ToolApprovalCard";
import {
  onSafetyShow,
  onContextUpdate,
  startSharingContext,
  stopSharingContext,
  getGreeting,
  type ContextStatus,
} from "@/lib/tauri";

export default function App() {
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [safetyVisible, setSafetyVisible] = useState(false);
  const [showVoiceSetup, setShowVoiceSetup] = useState(false);
  const [aboutOpen, setAboutOpen] = useState(false);
  const [historyOpen, setHistoryOpen] = useState(false);
  const [ctx, setCtx] = useState<ContextStatus>({ sharing: false });

  const { settings, load: loadSettings, loaded } = useSettingsStore();
  useConversationSync(settings.selected_project_id);
  const providerReady = useReadinessStore((s) => s.status === "ready");

  const onboardingDone = settings.onboarding_done === "true";

  useEffect(() => {
    loadSettings();
  }, [loadSettings]);

  // Wire up Tauri event listeners
  useEffect(() => {
    const unlisteners: Array<() => void> = [];
    let disposed = false;

    Promise.all([
      onSafetyShow(settings.selected_project_id, () => { if (!disposed) setSafetyVisible(true); }),
      onContextUpdate((s) => { if (!disposed) { setCtx(s); if (!s.sharing) void useSettingsStore.getState().load(); } }),
    ]).then((fns) => {
      if (disposed) { fns.forEach((fn) => fn()); return; }
      unlisteners.push(...fns);
    });

    return () => { disposed = true; unlisteners.forEach((fn) => fn()); };
  }, [settings.selected_project_id]);

  // Global keyboard shortcut: ? opens About, Esc closes all panels
  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      if (e.key === "?" && document.activeElement === document.body) {
        setAboutOpen(true);
      }
      if (e.key === "Escape") {
        setSettingsOpen(false);
        setAboutOpen(false);
        setShowVoiceSetup(false);
        setHistoryOpen(false);
      }
    };
    window.addEventListener("keydown", handler);
    return () => window.removeEventListener("keydown", handler);
  }, []);

  // Send greeting when the chat provider is ready (once per session)
  const [greeted, setGreeted] = useState(false);
  useEffect(() => {
    if (providerReady && onboardingDone && !greeted) {
      setGreeted(true);
      // Conversation snapshots own processing state, including admission rejection.
      void getGreeting(settings.selected_project_id).catch(() => undefined);
    }
  }, [providerReady, onboardingDone, greeted, settings.selected_project_id]);

  if (!loaded) {
    return (
      <div style={{ height: "100vh", display: "flex", alignItems: "center", justifyContent: "center", background: "var(--bg-base)" }}>
        <span style={{ fontSize: "13px", color: "var(--text-muted)" }}>Loading…</span>
      </div>
    );
  }

  if (!onboardingDone) {
    return <Onboarding onDone={() => loadSettings()} />;
  }

  return (
    <div
      style={{
        height: "100vh",
        display: "flex",
        flexDirection: "column",
        background: "var(--bg-base)",
        overflow: "hidden",
      }}
    >
      {/* Title bar */}
      <div className="titlebar">
        <span style={{ fontSize: "13px", fontWeight: 600, color: "var(--text-muted)" }}>
          {settings.companion_name}
        </span>
        <div style={{ display: "flex", gap: "8px", alignItems: "center" }}>
          <button
            type="button"
            onClick={() => ctx.sharing
              ? stopSharingContext().then(() => setCtx({ sharing: false }))
              : startSharingContext(settings.selected_project_id).then(setCtx).catch(() => undefined)
            }
            style={{
              ...titleBtnStyle,
              color: ctx.sharing ? "#60a5fa" : "var(--text-muted)",
              fontSize: "13px",
            }}
            aria-label={ctx.sharing ? "Stop sharing window context" : "Share window context"}
            title={ctx.sharing ? `Sharing: ${ctx.window_title ?? "active window"}` : "Share what you're working on"}
          >
            ◉
          </button>
          <button
            type="button"
            onClick={() => setHistoryOpen(true)}
            style={titleBtnStyle}
            aria-label="Conversation history"
            title="Conversation history"
          >
            ☰
          </button>
          <button
            type="button"
            onClick={() => setAboutOpen(true)}
            style={{ ...titleBtnStyle, fontSize: "13px" }}
            aria-label="About"
            title="About VoicePartner (press ?)"
          >
            ?
          </button>
          <button
            type="button"
            onClick={() => setSettingsOpen(true)}
            style={titleBtnStyle}
            aria-label="Settings"
            title="Settings"
          >
            ⚙
          </button>
          <div style={{ width: "1px", height: "14px", background: "var(--text-dim)", margin: "0 2px" }} />
          <button
            type="button"
            onClick={() => getCurrentWindow().minimize()}
            style={titleBtnStyle}
            aria-label="Minimize"
            title="Minimize"
          >
            −
          </button>
          <button
            type="button"
            onClick={() => getCurrentWindow().close()}
            style={{ ...titleBtnStyle, fontSize: "14px" }}
            aria-label="Close"
            title="Close"
          >
            ✕
          </button>
        </div>
      </div>

      <PartnerModeSwitch />
      <ProjectSwitcher />

      {/* Transcript */}
      <Transcript />

      {/* Voice visualizer */}
      <div style={{ padding: "8px 16px 4px" }}>
        <VoiceVisualizer />
      </div>

      <ToolApprovalCard projectId={settings.selected_project_id} />
      <Composer disabled={!providerReady} />

      {/* Voice button */}
      <div
        style={{
          padding: "12px 0 16px",
          display: "flex",
          justifyContent: "center",
          borderTop: "1px solid var(--text-dim)",
          background: "var(--bg-surface)",
        }}
      >
        <VoiceButton
          disabled={!providerReady}
          voiceReady={!!settings.whisper_binary}
          onNeedsSetup={() => setShowVoiceSetup(true)}
        />
      </div>

      {/* Status bar */}
      <StatusBar />

      {/* Overlays */}
      <HistoryPanel open={historyOpen} onClose={() => setHistoryOpen(false)} />
      <SettingsPanel open={settingsOpen} onClose={() => setSettingsOpen(false)} />
      <SafetyPanel visible={safetyVisible} onDismiss={() => setSafetyVisible(false)} />
      {showVoiceSetup && (
        <ModelSetupPanel onDone={() => setShowVoiceSetup(false)} />
      )}
      {aboutOpen && <AboutDialog onClose={() => setAboutOpen(false)} />}
    </div>
  );
}

const titleBtnStyle: React.CSSProperties = {
  background: "transparent",
  border: "none",
  color: "var(--text-muted)",
  fontSize: "16px",
  cursor: "pointer",
  padding: "2px 6px",
  borderRadius: "4px",
};
