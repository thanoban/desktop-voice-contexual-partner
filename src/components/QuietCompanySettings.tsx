import { useState } from "react";
import { useSettingsStore } from "@/store/settingsStore";
import type { Settings } from "@/lib/tauri";

/** Silent mode, opt-in check-ins and quiet hours. */
export function QuietCompanySettings() {
  const { settings, update } = useSettingsStore();
  const [error, setError] = useState("");
  const enabled = settings.checkins_enabled === "true";
  const paused = Number(settings.checkins_paused_until) > Date.now();

  const save = (key: keyof Settings, value: string) => {
    setError("");
    update(key, value).catch((reason) => setError(String(reason)));
  };

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: "8px", fontSize: "13px" }}>
      <label style={row}>
        <input type="checkbox" checked={settings.silent_mode === "true"} onChange={(e) => save("silent_mode", String(e.target.checked))} />
        Silent mode (show replies without speaking)
      </label>
      <label style={row}>
        <input type="checkbox" checked={enabled} onChange={(e) => save("checkins_enabled", String(e.target.checked))} />
        Occasional check-ins
      </label>
      {enabled && (
        <>
          <label style={row}>
            At most every
            <select value={settings.checkin_interval_minutes} onChange={(e) => save("checkin_interval_minutes", e.target.value)} style={field}>
              {[90, 120, 180, 240].map((minutes) => <option key={minutes} value={String(minutes)}>{minutes} minutes</option>)}
            </select>
          </label>
          <div style={row}>
            <label style={row}>Quiet from
              <input type="time" value={settings.quiet_hours_start} onChange={(e) => e.target.value && save("quiet_hours_start", e.target.value)} style={field} />
            </label>
            <label style={row}>to
              <input type="time" value={settings.quiet_hours_end} onChange={(e) => e.target.value && save("quiet_hours_end", e.target.value)} style={field} />
            </label>
          </div>
          <button type="button" style={{ ...field, cursor: "pointer", alignSelf: "flex-start" }}
            onClick={() => save("checkins_paused_until", paused ? "0" : String(Date.now() + 2 * 60 * 60 * 1000))}>
            {paused ? "Resume check-ins" : "In a meeting: pause for 2 hours"}
          </button>
          <p style={{ fontSize: "11px", color: "var(--text-muted)" }}>
            A quiet Windows notification with no private content. Never during quiet hours, Quiet focus, or an active conversation.
          </p>
        </>
      )}
      {error && <p role="alert" style={{ fontSize: "11px", color: "var(--error)" }}>{error}</p>}
    </div>
  );
}

const row: React.CSSProperties = { display: "flex", alignItems: "center", gap: "8px" };
const field: React.CSSProperties = {
  background: "var(--bg-elevated)", border: "1px solid var(--text-dim)", borderRadius: "6px",
  color: "var(--text-primary)", fontSize: "12px", padding: "5px 8px",
};
