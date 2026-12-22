import React, { useEffect, useState } from "react";
import { Activity, CheckCircle2, Clock, XCircle } from "lucide-react";
import { apiRequest, openEventStream } from "../api/client.js";
import RunSparkline from "../components/RunSparkline.jsx";
import StatusBadge from "../components/StatusBadge.jsx";
import { Alert, Card, EmptyState, StatCard } from "../components/ui/index.jsx";
import { formatDuration, formatRelativeTime } from "../lib/format.js";

const STATES = ["", "queued", "running", "succeeded", "failed", "cancelled"];

export default function RunsPage({ onOpenRun }) {
  const [runs, setRuns] = useState([]);
  const [stateFilter, setStateFilter] = useState("");
  const [nowMs, setNowMs] = useState(Date.now());
  const [error, setError] = useState("");

  async function load() {
    const query = stateFilter ? `?state=${encodeURIComponent(stateFilter)}` : "";
    const data = await apiRequest(`/runs${query}`);
    setRuns(data.items || []);
  }

  useEffect(() => {
    load().catch((e) => setError(e.message));
  }, [stateFilter]);

  useEffect(() => {
    const es = openEventStream("/events/stream", {
      "run.created": () => load().catch(() => {}),
      "run.state": () => load().catch(() => {})
    });
    const tick = setInterval(() => setNowMs(Date.now()), 1000);
    return () => {
      es.close();
      clearInterval(tick);
    };
  }, [stateFilter]);

  const counts = runs.reduce(
    (acc, r) => {
      if (r.state === "running" || r.state === "cancelling") acc.running += 1;
      else if (r.state === "queued") acc.queued += 1;
      else if (r.state === "succeeded") acc.ok += 1;
      else if (r.state === "failed" || r.state === "timed_out") acc.fail += 1;
      return acc;
    },
    { running: 0, queued: 0, ok: 0, fail: 0 }
  );

  return (
    <>
      <div className="page-header">
        <div>
          <h2 className="page-title">Queue & Runs</h2>
          <p className="page-subtitle">Real-time execution queue and history across all pipelines.</p>
        </div>
        <div className="tabs-list" role="tablist">
          {STATES.map((s) => (
            <button
              key={s || "all"}
              type="button"
              role="tab"
              aria-selected={stateFilter === s}
              className={`tab-trigger ${stateFilter === s ? "active" : ""}`}
              onClick={() => setStateFilter(s)}
            >
              {s || "all"}
            </button>
          ))}
        </div>
      </div>

      <div className="stats-grid">
        <StatCard label="Running" value={counts.running} icon={Activity} tone="run" />
        <StatCard label="Queued" value={counts.queued} icon={Clock} tone="warn" />
        <StatCard label="Succeeded" value={counts.ok} icon={CheckCircle2} tone="ok" />
        <StatCard label="Failed" value={counts.fail} icon={XCircle} tone="fail" />
      </div>

      <RunSparkline runs={runs} onOpenRun={onOpenRun} />

      <Alert variant="error" onDismiss={() => setError("")}>{error}</Alert>

      <Card style={{ overflow: "hidden" }}>
        {runs.length === 0 ? (
          <EmptyState
            icon={Activity}
            title="No runs found"
            description="Trigger a pipeline manually, via cron, or via webhook to see executions here."
          />
        ) : (
          <div className="table-wrap">
            <table className="ui-table">
              <thead>
                <tr>
                  <th>Run</th>
                  <th>State</th>
                  <th>Trigger</th>
                  <th>Ref</th>
                  <th>Duration</th>
                  <th>Wait Reason</th>
                  <th>Queued</th>
                </tr>
              </thead>
              <tbody>
                {runs.map((r) => (
                  <tr key={r.id} style={{ cursor: "pointer" }} onClick={() => onOpenRun(r.id)}>
                    <td className="mono" style={{ fontWeight: 700 }}>#{r.run_number}</td>
                    <td><StatusBadge status={r.state} /></td>
                    <td><span className="ui-code-pill">{r.trigger_type}</span></td>
                    <td className="mono">{r.ref_name || "-"}</td>
                    <td className="mono muted">
                      {formatDuration(r.started_at || r.queued_at, r.finished_at, nowMs)}
                    </td>
                    <td className="muted">{r.wait_reason || "-"}</td>
                    <td className="muted mono" style={{ fontSize: 12 }}>
                      {formatRelativeTime(r.queued_at)}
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
