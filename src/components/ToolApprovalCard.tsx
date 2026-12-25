import { useEffect, useRef, useState } from "react";
import {
  approveToolApproval,
  denyToolApproval,
  invokeMcpTool,
  onToolApproval,
  type ToolApprovalPrompt,
} from "@/lib/tauri";

/** Review card for a consequential tool call the companion proposed in chat. */
export function ToolApprovalCard({ projectId }: { projectId: string }) {
  const [queue, setQueue] = useState<ToolApprovalPrompt[]>([]);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const working = useRef(false);

  useEffect(() => {
    // Approvals belong to one workspace; never carry them into another.
    setQueue([]);
    setNotice("");
    let disposed = false;
    let unlisten: (() => void) | null = null;
    onToolApproval(projectId, (prompt) => {
      if (!disposed) { setNotice(""); setQueue((items) => [...items, prompt]); }
    }).then((fn) => { if (disposed) fn(); else unlisten = fn; }).catch(() => undefined);
    return () => { disposed = true; unlisten?.(); };
  }, [projectId]);

  const current = queue[0];

  const decide = async (approve: boolean) => {
    if (!current || working.current) return;
    working.current = true;
    setBusy(true);
    try {
      const { approval, request } = current;
      if (!approve) {
        await denyToolApproval(approval.id);
        setNotice(`${approval.tool_name} was not run.`);
      } else {
        await approveToolApproval(approval.id);
        const outcome = await invokeMcpTool({ ...request, approval_id: approval.id });
        if (outcome.status === "completed") {
          const detail = outcome.result?.summary ?? outcome.run.error ?? "";
          setNotice(`${approval.tool_name}: ${outcome.run.state.replace(/_/g, " ")}${detail ? ` — ${detail.slice(0, 300)}` : ""}`);
        } else {
          setNotice(outcome.status === "refused" ? outcome.message : `${approval.tool_name} needs a new review.`);
        }
      }
    } catch (error) {
      setNotice(String(error));
    } finally {
      // An approval is single use, so a failed attempt is never retried here.
      setQueue((items) => items.slice(1));
      working.current = false;
      setBusy(false);
    }
  };

  if (!current && !notice) return null;

  return (
    <div role="region" aria-label="Tool approval" style={{ margin: "0 16px 8px", padding: "10px 12px", borderRadius: "10px", border: "1px solid var(--warning)", background: "var(--bg-surface)", fontSize: "12px", display: "flex", flexDirection: "column", gap: "6px" }}>
      {current ? (
        <>
          <strong>Allow this once? {current.approval.target}</strong>
          <span style={{ color: "var(--text-muted)" }}>
            {current.approval.effect === "irreversible" ? "Cannot be undone" : "Sends data outside VoicePartner"} · To: {current.approval.data_destinations.join(", ")}
          </span>
          <pre style={{ maxHeight: "140px", overflow: "auto", whiteSpace: "pre-wrap", wordBreak: "break-word", background: "var(--bg-elevated)", padding: "6px 8px", borderRadius: "6px", fontSize: "11px" }}>
            {JSON.stringify(current.request.arguments, null, 2)}
          </pre>
          <div style={{ display: "flex", gap: "8px" }}>
            <button type="button" disabled={busy} onClick={() => void decide(false)} style={button}>Don&apos;t allow</button>
            <button type="button" disabled={busy} onClick={() => void decide(true)} style={{ ...button, borderColor: "var(--accent)", color: "var(--text-primary)" }}>Allow once</button>
          </div>
        </>
      ) : (
        <div role="status" style={{ display: "flex", gap: "8px", alignItems: "flex-start" }}>
          <span style={{ flex: 1, wordBreak: "break-word" }}>{notice}</span>
          <button type="button" onClick={() => setNotice("")} aria-label="Dismiss" style={button}>✕</button>
        </div>
      )}
    </div>
  );
}

const button: React.CSSProperties = {
  background: "transparent",
  border: "1px solid var(--text-dim)",
  borderRadius: "7px",
  color: "var(--text-muted)",
  fontSize: "12px",
  padding: "5px 10px",
  cursor: "pointer",
};
