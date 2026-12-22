import React, { useEffect, useState } from "react";
import { Pause, Play, Plus, Server, ShieldOff, Trash2 } from "lucide-react";
import { apiRequest } from "../api/client.js";
import StatusBadge from "../components/StatusBadge.jsx";
import {
  Alert,
  Button,
  Card,
  CardHeader,
  CopyButton,
  EmptyState,
  StatCard
} from "../components/ui/index.jsx";

export default function RunnersPage() {
  const [items, setItems] = useState([]);
  const [name, setName] = useState("");
  const [labels, setLabels] = useState("self-hosted,linux,shell");
  const [issuedToken, setIssuedToken] = useState(null);
  const [error, setError] = useState("");

  async function load() {
    const data = await apiRequest("/runners");
    setItems(data.items || []);
  }

  useEffect(() => {
    load().catch((e) => setError(e.message));
  }, []);

  async function registerRunner(e) {
    e.preventDefault();
    setError("");
    try {
      const res = await apiRequest("/runners", {
        method: "POST",
        body: {
          name,
          labels: labels.split(",").map((s) => s.trim()).filter(Boolean),
          max_concurrency: 2,
          executor_kinds: ["shell"]
        }
      });
      setIssuedToken(res.enrollment_token);
      setName("");
      await load();
    } catch (err) {
      setError(err.message);
    }
  }

  async function action(id, act) {
    setError("");
    try {
      await apiRequest(`/runners/${id}/${act}`, { method: "POST" });
      await load();
    } catch (err) {
      setError(err.message);
    }
  }

  async function removeRunner(runner) {
    if (!window.confirm(`Delete runner "${runner.name}"? Its token will be revoked permanently.`)) {
      return;
    }
    setError("");
    try {
      await apiRequest(`/runners/${runner.id}`, { method: "DELETE" });
      await load();
    } catch (err) {
      setError(err.message);
    }
  }

  const online = items.filter((r) => r.status === "online" || r.status === "busy").length;
  const slotsUsed = items.reduce((s, r) => s + (r.active_jobs || 0), 0);
  const slotsMax = items.reduce((s, r) => s + (r.max_concurrency || 0), 0);
  const agentCmd = issuedToken
    ? `flamingoo-cli --server ${window.location.origin} --token ${issuedToken} agent`
    : "";

  return (
    <>
      <div className="page-header">
        <div>
          <h2 className="page-title">Runners</h2>
          <p className="page-subtitle">Manage local and remote labeled worker agents.</p>
        </div>
      </div>

      <div className="stats-grid">
        <StatCard label="Registered" value={items.length} icon={Server} tone="primary" />
        <StatCard label="Online" value={online} icon={Play} tone="ok" />
        <StatCard label="Active Slots" value={`${slotsUsed}/${slotsMax}`} icon={Pause} tone="run" />
      </div>

      <Alert variant="error" onDismiss={() => setError("")}>{error}</Alert>

      <Card>
        <CardHeader title="Register Remote Runner" subtitle="Issues a one-time flr_ enrollment token." />
        <form className="ui-card-pad form-grid" onSubmit={registerRunner}>
          <div>
            <label className="ui-label" htmlFor="runner-name">Name</label>
            <input
              id="runner-name"
              className="ui-input"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="ubuntu-worker-1"
              required
            />
          </div>
          <div style={{ gridColumn: "span 2" }}>
            <label className="ui-label" htmlFor="runner-labels">Labels (comma-separated)</label>
            <input
              id="runner-labels"
              className="ui-input"
              value={labels}
              onChange={(e) => setLabels(e.target.value)}
              placeholder="self-hosted,linux,shell"
            />
          </div>
          <div>
            <Button variant="default" type="submit" style={{ width: "100%" }}>
              <Plus size={14} /> Register
            </Button>
          </div>
        </form>
      </Card>

      {issuedToken ? (
        <Alert variant="ok" onDismiss={() => setIssuedToken(null)}>
          <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
            <strong>Enrollment token created (shown once)</strong>
            <div className="row">
              <span className="ui-code-pill" style={{ overflowWrap: "anywhere", whiteSpace: "normal", height: "auto", padding: "4px 8px" }}>
                {agentCmd}
              </span>
              <CopyButton text={agentCmd} label="Copy command" />
            </div>
          </div>
        </Alert>
      ) : null}

      <Card style={{ overflow: "hidden" }}>
        {items.length === 0 ? (
          <EmptyState
            icon={Server}
            title="No runners registered"
            description="Register a worker above or start flamingoo-agent.service to execute jobs."
          />
        ) : (
          <div className="table-wrap">
            <table className="ui-table">
              <thead>
                <tr>
                  <th>Name</th>
                  <th>Status</th>
                  <th>Labels</th>
                  <th>Slots</th>
                  <th style={{ textAlign: "right" }}>Actions</th>
                </tr>
              </thead>
              <tbody>
                {items.map((r) => (
                  <tr key={r.id}>
                    <td style={{ fontWeight: 600 }}>{r.name}</td>
                    <td><StatusBadge status={r.status} /></td>
                    <td>
                      <div className="row">
                        {(r.labels || []).map((l) => (
                          <span key={l} className="ui-code-pill">{l}</span>
                        ))}
                      </div>
                    </td>
                    <td className="mono">{r.active_jobs}/{r.max_concurrency}</td>
                    <td>
                      <div className="row" style={{ justifyContent: "flex-end" }}>
                        {r.status === "draining" ? (
                          <Button variant="outline" size="sm" onClick={() => action(r.id, "undrain")}>
                            <Play size={12} /> Undrain
                          </Button>
                        ) : (
                          <Button variant="outline" size="sm" onClick={() => action(r.id, "drain")}>
                            <Pause size={12} /> Drain
                          </Button>
                        )}
                        <Button variant="outline" size="sm" onClick={() => action(r.id, "disable")}>
                          <ShieldOff size={12} /> Disable
                        </Button>
                        <Button
                          variant="destructive"
                          size="sm"
                          disabled={(r.active_jobs || 0) > 0}
                          title={(r.active_jobs || 0) > 0 ? "Cannot delete a runner with active jobs" : "Delete runner"}
                          onClick={() => removeRunner(r)}
                        >
                          <Trash2 size={12} /> Delete
                        </Button>
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Card>
    </>
  );
}
