import { useCallback, useEffect, useRef, useState } from "react";
import {
  addMcpServer,
  approveToolApproval,
  connectMcpServer,
  denyToolApproval,
  disconnectMcpServer,
  invokeMcpTool,
  listActivityLedger,
  listCapabilityGrants,
  listMcpServers,
  listMcpTools,
  listToolApprovals,
  removeMcpServer,
  revokeCapabilityGrant,
  setCapabilityGrant,
  setMcpToolEffect,
  type ActivityEntry,
  type CapabilityGrant,
  type EffectClass,
  type McpServer,
  type McpTool,
  type ToolApproval,
  type ToolCallRequest,
} from "@/lib/tauri";
import { useSettingsStore } from "@/store/settingsStore";

interface Props {
  open: boolean;
  onClose: () => void;
}

const EFFECT_LABELS: Record<EffectClass, string> = {
  read: "Read",
  reversible_write: "Reversible write",
  external_send: "External send",
  irreversible: "Irreversible",
};

const EFFECT_COLORS: Record<EffectClass, string> = {
  read: "var(--success)",
  reversible_write: "var(--accent)",
  external_send: "var(--warning)",
  irreversible: "var(--error)",
};

const STATE_COLORS: Record<ActivityEntry["state"], string> = {
  queued: "var(--text-muted)",
  awaiting_approval: "var(--warning)",
  running: "var(--accent)",
  succeeded: "var(--success)",
  failed: "var(--error)",
  cancellation_requested: "var(--warning)",
  cancelled: "var(--text-muted)",
  outcome_unknown: "var(--warning)",
};

export function IntegrationsPanel({ open, onClose }: Props) {
  const projectId = useSettingsStore((state) => state.settings.selected_project_id);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [servers, setServers] = useState<McpServer[]>([]);
  const [selected, setSelected] = useState<string | null>(null);
  const [tools, setTools] = useState<McpTool[]>([]);
  const [grants, setGrants] = useState<CapabilityGrant[]>([]);
  const [approvals, setApprovals] = useState<ToolApproval[]>([]);
  const [activity, setActivity] = useState<ActivityEntry[]>([]);
  const [adding, setAdding] = useState(false);
  const [notice, setNotice] = useState("");
  // Arguments of calls this panel started, so an approved call can be re-sent unchanged.
  const pendingCalls = useRef(new Map<string, ToolCallRequest>());

  const refresh = useCallback(async () => {
    try {
      const [nextServers, nextGrants, nextApprovals, nextActivity] = await Promise.all([
        listMcpServers(),
        listCapabilityGrants(projectId),
        listToolApprovals(true),
        listActivityLedger(50),
      ]);
      setServers(nextServers);
      setGrants(nextGrants);
      setApprovals(nextApprovals);
      setActivity(nextActivity);
      const current = selected && nextServers.some((s) => s.id === selected) ? selected : nextServers[0]?.id ?? null;
      setSelected(current);
      setTools(current ? await listMcpTools(current) : []);
    } catch (reason) {
      setError(String(reason));
    }
  }, [projectId, selected]);

  useEffect(() => {
    if (open) void refresh();
  }, [open, refresh]);

  if (!open) return null;

  const run = async (action: () => Promise<unknown>) => {
    setBusy(true);
    setError("");
    setNotice("");
    try {
      await action();
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
      await refresh();
    }
  };

  const invoke = (request: ToolCallRequest) =>
    run(async () => {
      const outcome = await invokeMcpTool(request);
      if (outcome.status === "refused") {
        setError(outcome.message);
      } else if (outcome.status === "approval_required") {
        pendingCalls.current.set(outcome.approval.id, request);
        setNotice("Review the pending approval below before this runs.");
      } else {
        if (request.approval_id) pendingCalls.current.delete(request.approval_id);
        const { run: entry, result } = outcome;
        setNotice(
          `${entry.tool_name}: ${entry.state.replace(/_/g, " ")}${result ? ` — ${result.summary.slice(0, 300)}` : entry.error ? ` — ${entry.error}` : ""}`,
        );
      }
    });

  const server = servers.find((s) => s.id === selected) ?? null;

  return (
    <div style={overlay} onClick={onClose}>
      <div style={dialog} onClick={(e) => e.stopPropagation()}>
        <div style={header}>
          <div>
            <h2 style={{ fontSize: "15px", fontWeight: 600 }}>Integrations</h2>
            <p style={{ fontSize: "11px", color: "var(--text-muted)", marginTop: "2px" }}>
              MCP tools start disabled. Nothing runs without a grant for this workspace; external or irreversible
              actions need your approval every time.
            </p>
          </div>
          <button type="button" onClick={onClose} style={iconBtn} aria-label="Close integrations">✕</button>
        </div>

        <div style={{ overflowY: "auto", flex: 1, padding: "12px 16px", display: "flex", flexDirection: "column", gap: "16px" }}>
          {error && <p role="alert" style={{ color: "var(--error)", fontSize: "12px" }}>{error}</p>}
          {notice && <p role="status" style={{ color: "var(--text-primary)", fontSize: "12px" }}>{notice}</p>}

          <section style={sectionStyle}>
            <SectionTitle>Servers</SectionTitle>
            {servers.length === 0 && <Muted>No integrations configured.</Muted>}
            {servers.map((s) => (
              <div
                key={s.id}
                style={{ ...card, borderColor: s.id === selected ? "var(--accent-dim)" : "var(--bg-elevated)" }}
                onClick={() => { setSelected(s.id); void listMcpTools(s.id).then(setTools).catch((r) => setError(String(r))); }}
              >
                <div style={{ display: "flex", alignItems: "center", gap: "8px" }}>
                  <strong style={{ fontSize: "13px", flex: 1 }}>{s.display_name}</strong>
                  <Badge color={s.connected ? "var(--success)" : "var(--text-muted)"}>
                    {s.connected ? "connected" : s.health.replace(/_/g, " ")}
                  </Badge>
                </div>
                <Muted>
                  {s.adapter_id === "mcp_stdio" ? "Local process" : s.locality === "remote" ? "Remote HTTPS" : "Local HTTP"} · {s.endpoint}
                </Muted>
                <Muted>
                  {s.server_name ? `${s.server_name} ${s.server_version ?? ""} · protocol ${s.supported_version ?? "?"} · ` : ""}
                  {s.tool_count} tools · downstream data use {s.downstream_data_policy.replace(/_/g, " ")}
                </Muted>
                {s.last_error && <p style={{ fontSize: "11px", color: "var(--error)" }}>{s.last_error}</p>}
                <div style={{ display: "flex", gap: "6px", marginTop: "4px" }}>
                  <button type="button" disabled={busy} style={secondaryBtn}
                    onClick={(e) => { e.stopPropagation(); void run(async () => {
                      const report = await connectMcpServer(s.id);
                      const { added, changed, removed } = report.discovery;
                      setNotice(`Discovered ${report.server.tool_count} tools (${added.length} new, ${changed.length} changed — review again, ${removed.length} removed).`);
                    }); }}>
                    {s.connected ? "Refresh tools" : "Connect"}
                  </button>
                  {s.connected && (
                    <button type="button" disabled={busy} style={secondaryBtn}
                      onClick={(e) => { e.stopPropagation(); void run(() => disconnectMcpServer(s.id)); }}>
                      Disconnect
                    </button>
                  )}
                  <button type="button" disabled={busy} style={dangerBtn}
                    onClick={(e) => { e.stopPropagation(); void run(() => removeMcpServer(s.id)); }}>
                    Remove
                  </button>
                </div>
              </div>
            ))}
            {adding ? (
              <AddServerForm busy={busy} onCancel={() => setAdding(false)}
                onSubmit={(input) => run(async () => { await addMcpServer(input); setAdding(false); })} />
            ) : (
              <button type="button" style={{ ...secondaryBtn, alignSelf: "flex-start" }} onClick={() => setAdding(true)}>
                Add MCP server…
              </button>
            )}
          </section>

          {server && (
            <section style={sectionStyle}>
              <SectionTitle>Tools · {server.display_name}</SectionTitle>
              {tools.length === 0 && <Muted>No tools discovered yet. Connect to run discovery.</Muted>}
              {tools.map((tool) => (
                <ToolRow
                  key={tool.name}
                  tool={tool}
                  busy={busy}
                  connected={server.connected}
                  grant={grants.find((g) => g.connection_id === tool.connection_id && g.tool_name === tool.name && g.project_id === projectId) ?? null}
                  onReview={(effect) => run(() => setMcpToolEffect(tool.connection_id, tool.name, tool.schema_hash, effect))}
                  onGrant={() => run(() => setCapabilityGrant(tool.connection_id, tool.name, projectId))}
                  onRevoke={(id) => run(() => revokeCapabilityGrant(id))}
                  onInvoke={(args) => invoke({ server_id: tool.connection_id, tool_name: tool.name, project_id: projectId, arguments: args })}
                  onError={setError}
                />
              ))}
            </section>
          )}

          <section style={sectionStyle}>
            <SectionTitle>Pending approvals</SectionTitle>
            {approvals.length === 0 && <Muted>Nothing waiting for review.</Muted>}
            {approvals.map((approval) => {
              const request = pendingCalls.current.get(approval.id);
              return (
                <div key={approval.id} style={card}>
                  <div style={{ display: "flex", gap: "8px", alignItems: "center" }}>
                    <strong style={{ fontSize: "12px", flex: 1 }}>{approval.target}</strong>
                    <Badge color={EFFECT_COLORS[approval.effect]}>{EFFECT_LABELS[approval.effect]}</Badge>
                  </div>
                  <Muted>To: {approval.data_destinations.join(", ")} · expires {formatTime(approval.expires_at)}</Muted>
                  {approval.change_preview && <pre style={preStyle}>{approval.change_preview}</pre>}
                  <div style={{ display: "flex", gap: "6px" }}>
                    {approval.state === "pending" && (
                      <>
                        <button type="button" disabled={busy} style={primaryBtn} onClick={() => run(() => approveToolApproval(approval.id))}>
                          Approve once
                        </button>
                        <button type="button" disabled={busy} style={secondaryBtn} onClick={() => run(() => denyToolApproval(approval.id))}>
                          Deny
                        </button>
                      </>
                    )}
                    {approval.state === "approved" && request && (
                      <button type="button" disabled={busy} style={primaryBtn} onClick={() => invoke({ ...request, approval_id: approval.id })}>
                        Run approved action
                      </button>
                    )}
                    {approval.state === "approved" && !request && <Muted>Approved; waiting for the requester to run it.</Muted>}
                  </div>
                </div>
              );
            })}
          </section>

          <section style={sectionStyle}>
            <SectionTitle>Activity</SectionTitle>
            {activity.length === 0 && <Muted>No tool activity yet.</Muted>}
            {activity.map((entry) => (
              <div key={entry.id} style={{ ...card, gap: "2px" }}>
                <div style={{ display: "flex", gap: "8px", alignItems: "center" }}>
                  <span style={{ fontSize: "12px", flex: 1 }}>{entry.tool_name}</span>
                  <Badge color={STATE_COLORS[entry.state]}>{entry.state.replace(/_/g, " ")}</Badge>
                </div>
                <Muted>
                  {formatTime(entry.created_at)} · {EFFECT_LABELS[entry.effect]} · {entry.dispatched_at ? "dispatched" : "not dispatched"}
                </Muted>
                {entry.summary && <p style={{ fontSize: "11px", color: "var(--text-primary)", whiteSpace: "pre-wrap" }}>{entry.summary.slice(0, 400)}</p>}
                {entry.error && <p style={{ fontSize: "11px", color: entry.state === "outcome_unknown" ? "var(--warning)" : "var(--error)" }}>{entry.error}</p>}
              </div>
            ))}
          </section>
        </div>
      </div>
    </div>
  );
}

function ToolRow({ tool, grant, busy, connected, onReview, onGrant, onRevoke, onInvoke, onError }: {
  tool: McpTool;
  grant: CapabilityGrant | null;
  busy: boolean;
  connected: boolean;
  onReview: (effect: EffectClass | null) => void;
  onGrant: () => void;
  onRevoke: (grantId: string) => void;
  onInvoke: (args: Record<string, unknown>) => void;
  onError: (message: string) => void;
}) {
  const [argsText, setArgsText] = useState("{}");
  const [showRun, setShowRun] = useState(false);
  const currentGrant = grant && grant.schema_hash === tool.schema_hash ? grant : null;
  const raisedByServer = tool.user_effect && tool.effect !== tool.user_effect;

  const submit = () => {
    try {
      const parsed: unknown = JSON.parse(argsText);
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) throw new Error("Arguments must be a JSON object");
      onInvoke(parsed as Record<string, unknown>);
    } catch (reason) {
      onError(String(reason));
    }
  };

  return (
    <div style={{ ...card, opacity: tool.available ? 1 : 0.5 }}>
      <div style={{ display: "flex", gap: "8px", alignItems: "center" }}>
        <code style={{ fontSize: "12px", flex: 1 }}>{tool.title ?? tool.name}</code>
        <Badge color={EFFECT_COLORS[tool.effect]}>{tool.user_effect ? EFFECT_LABELS[tool.effect] : "Unreviewed"}</Badge>
      </div>
      {tool.description && <Muted>{tool.description.slice(0, 240)}</Muted>}
      <Muted>
        Server hint: {tool.annotation_hint ? EFFECT_LABELS[tool.annotation_hint] : "none"} (hints never lower your review)
        {raisedByServer ? ` · raised to ${EFFECT_LABELS[tool.effect]} by server hint` : ""}
        {!tool.available ? " · no longer listed" : ""}
      </Muted>
      <div style={{ display: "flex", gap: "6px", alignItems: "center", flexWrap: "wrap" }}>
        <select
          aria-label={`Effect review for ${tool.name}`}
          value={tool.user_effect ?? ""}
          disabled={busy}
          onChange={(e) => onReview((e.target.value || null) as EffectClass | null)}
          style={selectStyle}
        >
          <option value="">Unreviewed (treated as irreversible)</option>
          {(Object.keys(EFFECT_LABELS) as EffectClass[]).map((effect) => (
            <option key={effect} value={effect}>{EFFECT_LABELS[effect]}</option>
          ))}
        </select>
        {currentGrant ? (
          <button type="button" disabled={busy} style={secondaryBtn} onClick={() => onRevoke(currentGrant.id)}>
            Revoke grant
          </button>
        ) : (
          <button type="button" disabled={busy || !tool.available} style={secondaryBtn} onClick={onGrant}>
            Grant in this workspace
          </button>
        )}
        {currentGrant && connected && (
          <button type="button" disabled={busy} style={secondaryBtn} onClick={() => setShowRun((v) => !v)}>
            {showRun ? "Hide" : "Run…"}
          </button>
        )}
      </div>
      {showRun && (
        <div style={{ display: "flex", flexDirection: "column", gap: "6px" }}>
          <textarea
            aria-label={`Arguments for ${tool.name}`}
            value={argsText}
            onChange={(e) => setArgsText(e.target.value)}
            rows={4}
            style={{ ...selectStyle, fontFamily: "monospace", resize: "vertical" }}
          />
          <button type="button" disabled={busy} style={{ ...primaryBtn, alignSelf: "flex-start" }} onClick={submit}>
            Run tool
          </button>
        </div>
      )}
    </div>
  );
}

const PRESETS = [
  {
    name: "n8n",
    placeholder: "https://your-n8n/mcp/… (http only for localhost)",
    help: "In n8n, add an MCP Server Trigger with bearer authentication to a workflow, activate it, then paste its production URL and token.",
  },
  {
    name: "Zapier",
    placeholder: "https://… from Zapier MCP",
    help: "In Zapier MCP, create a server and choose its actions, then paste its URL and token. Zapier runs in the cloud, so chat can use it only in Hybrid or Cloud mode.",
  },
];

function AddServerForm({ busy, onCancel, onSubmit }: {
  busy: boolean;
  onCancel: () => void;
  onSubmit: (input: Parameters<typeof addMcpServer>[0]) => void;
}) {
  const [name, setName] = useState("");
  const [kind, setKind] = useState<"stdio" | "http">("stdio");
  const [executable, setExecutable] = useState("");
  const [args, setArgs] = useState("");
  const [cwd, setCwd] = useState("");
  const [url, setUrl] = useState("");
  const [token, setToken] = useState("");
  const [hint, setHint] = useState<(typeof PRESETS)[number] | null>(null);

  const submit = () =>
    onSubmit({
      display_name: name,
      transport:
        kind === "stdio"
          ? { kind, executable, args: args.split("\n").map((a) => a.trim()).filter(Boolean), cwd: cwd.trim() || null }
          : { kind, url },
      bearer_token: kind === "http" && token ? token : null,
    });

  return (
    <div style={{ ...card, gap: "6px" }}>
      <div style={{ display: "flex", gap: "6px", alignItems: "center", flexWrap: "wrap" }}>
        <Muted>Start from:</Muted>
        {PRESETS.map((preset) => (
          <button key={preset.name} type="button" style={secondaryBtn}
            onClick={() => { setKind("http"); setName(preset.name); setHint(preset); }}>
            {preset.name}
          </button>
        ))}
      </div>
      {hint && kind === "http" && <Muted>{hint.help}</Muted>}
      <input aria-label="Integration name" placeholder="Name" value={name} onChange={(e) => setName(e.target.value)} style={selectStyle} />
      <select aria-label="Transport" value={kind} onChange={(e) => setKind(e.target.value as "stdio" | "http")} style={selectStyle}>
        <option value="stdio">Local program (stdio)</option>
        <option value="http">Streamable HTTP endpoint</option>
      </select>
      {kind === "stdio" ? (
        <>
          <input aria-label="Executable" placeholder="Executable, e.g. C:\Program Files\nodejs\node.exe" value={executable}
            onChange={(e) => setExecutable(e.target.value)} style={selectStyle} />
          <textarea aria-label="Arguments" placeholder="One argument per line (no shell)" value={args}
            onChange={(e) => setArgs(e.target.value)} rows={3} style={{ ...selectStyle, fontFamily: "monospace" }} />
          <input aria-label="Working directory" placeholder="Working directory (optional, absolute)" value={cwd}
            onChange={(e) => setCwd(e.target.value)} style={selectStyle} />
        </>
      ) : (
        <>
          <input aria-label="Endpoint URL" placeholder={hint?.placeholder ?? "https://… (http only for localhost)"} value={url}
            onChange={(e) => setUrl(e.target.value)} style={selectStyle} />
          <input aria-label="Bearer token" type="password" placeholder="Bearer token (optional, stored in Windows Credential Manager)"
            value={token} onChange={(e) => setToken(e.target.value)} style={selectStyle} autoComplete="off" />
        </>
      )}
      <div style={{ display: "flex", gap: "6px" }}>
        <button type="button" disabled={busy} style={primaryBtn} onClick={submit}>Add</button>
        <button type="button" style={secondaryBtn} onClick={onCancel}>Cancel</button>
      </div>
    </div>
  );
}

function SectionTitle({ children }: { children: React.ReactNode }) {
  return (
    <h3 style={{ fontSize: "12px", fontWeight: 600, color: "var(--text-muted)", textTransform: "uppercase", letterSpacing: "0.06em" }}>
      {children}
    </h3>
  );
}

function Muted({ children }: { children: React.ReactNode }) {
  return <p style={{ fontSize: "11px", color: "var(--text-muted)", lineHeight: 1.5 }}>{children}</p>;
}

function Badge({ color, children }: { color: string; children: React.ReactNode }) {
  return (
    <span style={{ fontSize: "10px", color, border: `1px solid ${color}`, borderRadius: "999px", padding: "1px 7px", whiteSpace: "nowrap" }}>
      {children}
    </span>
  );
}

function formatTime(ms: number): string {
  return new Date(ms).toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
}

const overlay: React.CSSProperties = {
  position: "fixed",
  inset: 0,
  background: "rgba(0,0,0,0.75)",
  display: "flex",
  alignItems: "center",
  justifyContent: "center",
  zIndex: 200,
  padding: "20px",
};

const dialog: React.CSSProperties = {
  width: "100%",
  maxWidth: "560px",
  maxHeight: "85vh",
  background: "var(--bg-surface)",
  borderRadius: "16px",
  border: "1px solid var(--text-dim)",
  display: "flex",
  flexDirection: "column",
  overflow: "hidden",
};

const header: React.CSSProperties = {
  display: "flex",
  justifyContent: "space-between",
  alignItems: "flex-start",
  gap: "12px",
  padding: "16px 18px",
  borderBottom: "1px solid var(--text-dim)",
  flexShrink: 0,
};

const sectionStyle: React.CSSProperties = { display: "flex", flexDirection: "column", gap: "8px" };

const card: React.CSSProperties = {
  display: "flex",
  flexDirection: "column",
  gap: "4px",
  padding: "10px 12px",
  borderRadius: "10px",
  border: "1px solid var(--bg-elevated)",
  background: "var(--bg-base)",
  cursor: "default",
};

const preStyle: React.CSSProperties = {
  fontSize: "11px",
  background: "var(--bg-elevated)",
  padding: "6px 8px",
  borderRadius: "6px",
  maxHeight: "160px",
  overflow: "auto",
  whiteSpace: "pre-wrap",
  wordBreak: "break-word",
};

const selectStyle: React.CSSProperties = {
  background: "var(--bg-elevated)",
  border: "1px solid var(--text-dim)",
  borderRadius: "6px",
  padding: "6px 8px",
  color: "var(--text-primary)",
  fontSize: "12px",
};

const iconBtn: React.CSSProperties = {
  background: "transparent",
  border: "none",
  color: "var(--text-muted)",
  fontSize: "14px",
  cursor: "pointer",
  padding: "3px 6px",
  borderRadius: "4px",
  flexShrink: 0,
};

const secondaryBtn: React.CSSProperties = {
  background: "transparent",
  border: "1px solid var(--text-dim)",
  borderRadius: "7px",
  color: "var(--text-muted)",
  fontSize: "12px",
  padding: "5px 10px",
  cursor: "pointer",
};

const primaryBtn: React.CSSProperties = {
  ...secondaryBtn,
  background: "var(--accent-dim)",
  border: "1px solid var(--accent)",
  color: "var(--text-primary)",
};

const dangerBtn: React.CSSProperties = {
  background: "rgba(239,68,68,0.15)",
  border: "1px solid rgba(239,68,68,0.4)",
  borderRadius: "7px",
  color: "#f87171",
  fontSize: "12px",
  padding: "5px 10px",
  cursor: "pointer",
};
