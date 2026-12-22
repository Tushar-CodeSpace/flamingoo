import React, { useEffect, useMemo, useState } from "react";
import {
  Activity,
  Archive,
  ArrowRight,
  CheckCircle2,
  GitBranch,
  KeyRound,
  Play,
  RefreshCw,
  Server
} from "lucide-react";
import { apiRequest, openEventStream } from "../api/client.js";
import RunSparkline from "../components/RunSparkline.jsx";
import StatusBadge from "../components/StatusBadge.jsx";
import { Alert, Badge, Button, Card, CardHeader, EmptyState, StatCard } from "../components/ui/index.jsx";
import { useToast } from "../components/ui/Toast.jsx";
import { formatDuration, formatRelativeTime } from "../lib/format.js";

const SEGMENTS = [
  { key: "succeeded", label: "Succeeded", color: "var(--status-ok)" },
  { key: "running", label: "Running", color: "var(--status-run)" },
  { key: "queued", label: "Queued", color: "var(--status-warn)" },
  { key: "failed", label: "Failed", color: "var(--status-fail)" },
  { key: "cancelled", label: "Cancelled", color: "var(--status-skip)" }
];

export default function DashboardPage({ onNavigate, onOpenRun }) {
  const [runs, setRuns] = useState([]);
  const [pipelines, setPipelines] = useState([]);
  const [runners, setRunners] = useState([]);
  const [artifactCount, setArtifactCount] = useState(0);
  const [secretCount, setSecretCount] = useState(0);
  const [loading, setLoading] = useState(true);
  const [triggering, setTriggering] = useState("");
  const [nowMs, setNowMs] = useState(Date.now());
  const [error, setError] = useState("");
  const toast = useToast();

  async function loadAll() {
    try {
      const [runsRes, pipeRes, runnerRes, artRes, secRes] = await Promise.all([
        apiRequest("/runs?limit=60"),
        apiRequest("/pipelines"),
        apiRequest("/runners"),
        apiRequest("/artifacts").catch(() => ({ items: [] })),
        apiRequest("/secrets").catch(() => ({ items: [] }))
      ]);
      setRuns(runsRes?.items || []);
      setPipelines(pipeRes?.items || []);
      setRunners(runnerRes?.items || []);
      setArtifactCount((artRes?.items || []).length);
      setSecretCount((secRes?.items || []).length);
      setError("");
    } catch (err) {
      setError(err.message);
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => {
    loadAll();
    const es = openEventStream("/events/stream", {
      "run.created": () => loadAll(),
      "run.state": () => loadAll()
    });
    const refresh = setInterval(() => loadAll(), 15000);
    const clock = setInterval(() => setNowMs(Date.now()), 1000);
    return () => {
      es.close();
      clearInterval(refresh);
      clearInterval(clock);
    };
  }, []);

  async function triggerPipeline(slug) {
    setTriggering(slug);
    try {
      const created = await apiRequest(`/pipelines/${encodeURIComponent(slug)}/runs`, {
        method: "POST",
        body: { ref_name: "main", priority: 50 }
      });
      toast.push(`Triggered run #${created.run_number}`, "ok", slug);
      onOpenRun(created.id);
    } catch (err) {
      setError(err.message);
    } finally {
      setTriggering("");
    }
  }

  const stats = useMemo(() => {
    const dist = { succeeded: 0, running: 0, queued: 0, failed: 0, cancelled: 0 };
    for (const r of runs) {
      if (r.state === "succeeded") dist.succeeded += 1;
      else if (r.state === "running" || r.state === "cancelling") dist.running += 1;
      else if (r.state === "queued") dist.queued += 1;
      else if (r.state === "failed" || r.state === "timed_out") dist.failed += 1;
      else dist.cancelled += 1;
    }
    const terminal = dist.succeeded + dist.failed;
    const successRate = terminal > 0 ? Math.round((dist.succeeded / terminal) * 100) : null;
    const enabledPipelines = pipelines.filter((p) => p.enabled).length;
    const onlineRunners = runners.filter((r) => r.status === "online" || r.status === "busy").length;
    const slotsUsed = runners.reduce((sum, r) => sum + (r.active_jobs || 0), 0);
    const slotsMax = runners.reduce((sum, r) => sum + (r.max_concurrency || 0), 0);
    const slotPct = slotsMax > 0 ? Math.min(100, Math.round((slotsUsed / slotsMax) * 100)) : 0;
    return {
      dist,
      totalRuns: runs.length,
      terminal,
      successRate,
      enabledPipelines,
      onlineRunners,
      slotsUsed,
      slotsMax,
      slotPct
    };
  }, [runs, pipelines, runners]);

  const recentRuns = runs.slice(0, 8);
  const topPipelines = pipelines.slice(0, 6);

  return (
    <>
      <div className="page-header">
        <div>
          <div className="row" style={{ gap: 10 }}>
            <h2 className="page-title">Overview</h2>
            <Badge variant="ok" dot>Live</Badge>
          </div>
          <p className="page-subtitle">
            Control-plane health, execution throughput, runner utilization, and quick launches.
          </p>
        </div>
        <div className="row">
          <Button variant="outline" size="sm" onClick={() => loadAll()}>
            <RefreshCw size={13} /> Refresh
          </Button>
          <Button variant="outline" size="sm" onClick={() => onNavigate("runs")}>
            <Activity size={13} /> Queue &amp; Runs
          </Button>
          <Button variant="default" size="sm" onClick={() => onNavigate("pipelines")}>
            <GitBranch size={13} /> Pipelines
          </Button>
        </div>
      </div>

      <Alert variant="error" onDismiss={() => setError("")}>{error}</Alert>

      <div className="dash-kpi-grid">
        <StatCard
          label="Success Rate"
          value={stats.successRate === null ? "-" : `${stats.successRate}%`}
          hint={stats.terminal > 0 ? `${stats.dist.succeeded}/${stats.terminal} terminal runs` : "No completed runs yet"}
          icon={CheckCircle2}
          tone={stats.successRate !== null && stats.successRate < 80 ? "warn" : "ok"}
        />
        <StatCard
          label="Active & Queued"
          value={stats.dist.running + stats.dist.queued}
          hint={`${stats.dist.running} running · ${stats.dist.queued} queued`}
          icon={Activity}
          tone={stats.dist.running > 0 ? "run" : stats.dist.queued > 0 ? "warn" : ""}
        />
        <StatCard
          label="Runner Slots"
          value={`${stats.slotsUsed}/${stats.slotsMax}`}
          hint={`${stats.onlineRunners}/${runners.length} online · ${stats.slotPct}% busy`}
          icon={Server}
          tone={stats.onlineRunners > 0 ? "primary" : "fail"}
        />
        <StatCard
          label="Pipelines"
          value={pipelines.length}
          hint={`${stats.enabledPipelines} enabled`}
          icon={GitBranch}
          tone="primary"
        />
        <StatCard
          label="Artifacts & Secrets"
          value={`${artifactCount} / ${secretCount}`}
          hint="Stored artifacts / vault keys"
          icon={Archive}
          tone=""
        />
      </div>

      <div className="dash-grid-main">
        <div className="dash-col">
          <RunSparkline runs={runs} onOpenRun={onOpenRun} />

          <Card>
            <CardHeader
              title="Run Outcome Distribution"
              subtitle={`Breakdown across the latest ${stats.totalRuns} executions.`}
              right={<span className="ui-code-pill">{stats.totalRuns} total</span>}
            />
            <div className="ui-card-pad">
              {stats.totalRuns === 0 ? (
                <div className="muted" style={{ fontSize: 12.5 }}>
                  Trigger a pipeline run to populate execution metrics.
                </div>
              ) : (
                <>
                  <div className="dash-stack-bar" role="img" aria-label="Run outcome distribution">
                    {SEGMENTS.map((seg) => {
                      const count = stats.dist[seg.key];
                      if (!count) {
                        return null;
                      }
                      const pct = (count / stats.totalRuns) * 100;
                      return (
                        <div
                          key={seg.key}
                          className="dash-stack-seg"
                          style={{ width: `${pct}%`, background: seg.color }}
                          title={`${seg.label}: ${count} (${Math.round(pct)}%)`}
                        />
                      );
                    })}
                  </div>
                  <div className="dash-legend">
                    {SEGMENTS.map((seg) => {
                      const count = stats.dist[seg.key];
                      const pct = stats.totalRuns > 0 ? Math.round((count / stats.totalRuns) * 100) : 0;
                      return (
                        <div key={seg.key} className="dash-legend-item">
                          <span className="dash-swatch" style={{ background: seg.color }} />
                          <span className="muted">{seg.label}</span>
                          <strong className="mono">{count}</strong>
                          <span className="muted mono" style={{ fontSize: 11 }}>{pct}%</span>
                        </div>
                      );
                    })}
                  </div>
                </>
              )}
            </div>
          </Card>
        </div>

        <Card className="dash-stretch">
          <CardHeader
            title="Runner Capacity"
            subtitle="Live worker health and slot utilization."
            right={
              <Button variant="ghost" size="sm" onClick={() => onNavigate("runners")}>
                Manage <ArrowRight size={12} />
              </Button>
            }
          />
          {runners.length === 0 ? (
            <EmptyState
              icon={Server}
              title="No runners connected"
              description="Register a worker or start flamingoo-agent.service to execute jobs."
              action={
                <Button variant="outline" size="sm" onClick={() => onNavigate("runners")}>
                  Open Runners
                </Button>
              }
            />
          ) : (
            <div className="dash-list">
              {runners.map((r) => {
                const used = r.active_jobs || 0;
                const max = Math.max(1, r.max_concurrency || 1);
                const pct = Math.min(100, Math.round((used / max) * 100));
                const tone =
                  r.status === "disabled" || r.status === "offline"
                    ? "var(--status-fail)"
                    : r.status === "draining"
                      ? "var(--status-warn)"
                      : pct > 0
                        ? "var(--status-run)"
                        : "var(--status-ok)";
                return (
                  <div key={r.id} className="dash-list-row">
                    <div className="space-between" style={{ width: "100%", flexWrap: "nowrap" }}>
                      <div className="row" style={{ gap: 8, minWidth: 0, flexWrap: "nowrap" }}>
                        <span style={{ fontWeight: 600 }} className="truncate">{r.name}</span>
                        <StatusBadge status={r.status} />
                      </div>
                      <span className="mono muted" style={{ fontSize: 11.5, flexShrink: 0 }}>
                        {used}/{r.max_concurrency || 0} slots
                      </span>
                    </div>
                    <div className="dash-meter">
                      <div className="dash-meter-fill" style={{ width: `${pct}%`, background: tone }} />
                    </div>
                    <div className="row" style={{ gap: 4 }}>
                      {(r.labels || []).slice(0, 4).map((l) => (
                        <span key={l} className="ui-code-pill" style={{ height: 19, fontSize: 10.5 }}>{l}</span>
                      ))}
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </Card>
      </div>

      <div className="dash-grid-sub">
        <Card style={{ overflow: "hidden" }}>
          <CardHeader
            title="Recent Executions"
            subtitle="Click any run to inspect its DAG and live logs."
            right={
              <Button variant="ghost" size="sm" onClick={() => onNavigate("runs")}>
                View all <ArrowRight size={12} />
              </Button>
            }
          />
          {!loading && recentRuns.length === 0 ? (
            <EmptyState
              icon={Activity}
              title="No runs yet"
              description="Trigger one of your pipelines to see live activity."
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
                    <th>Queued</th>
                  </tr>
                </thead>
                <tbody>
                  {recentRuns.map((r) => (
                    <tr key={r.id} style={{ cursor: "pointer" }} onClick={() => onOpenRun(r.id)}>
                      <td className="mono" style={{ fontWeight: 700 }}>#{r.run_number}</td>
                      <td><StatusBadge status={r.state} /></td>
                      <td><span className="ui-code-pill">{r.trigger_type}</span></td>
                      <td className="mono">{r.ref_name || "-"}</td>
                      <td className="mono muted">
                        {formatDuration(r.started_at || r.queued_at, r.finished_at, nowMs)}
                      </td>
                      <td className="mono muted" style={{ fontSize: 12 }}>
                        {formatRelativeTime(r.queued_at)}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </Card>

        <Card className="dash-stretch">
          <CardHeader
            title="Quick Launch"
            subtitle="Trigger configured pipelines in one click."
            right={
              <Button variant="ghost" size="sm" onClick={() => onNavigate("pipelines")}>
                All <ArrowRight size={12} />
              </Button>
            }
          />
          {topPipelines.length === 0 ? (
            <EmptyState
              icon={GitBranch}
              title="No pipelines yet"
              description="Create your first YAML workflow to automate builds or SSH tasks."
              action={
                <Button variant="default" size="sm" onClick={() => onNavigate("pipelines")}>
                  Create Pipeline
                </Button>
              }
            />
          ) : (
            <div className="dash-list">
              {topPipelines.map((p) => (
                <div key={p.id} className="dash-pipeline-row">
                  <div style={{ minWidth: 0 }}>
                    <div className="row" style={{ gap: 7, flexWrap: "nowrap" }}>
                      <span className="truncate" style={{ fontWeight: 600 }}>{p.name || p.slug}</span>
                      <span className="ui-code-pill" style={{ height: 19, fontSize: 10.5 }}>
                        v{p.current_version}
                      </span>
                    </div>
                    <div className="mono muted truncate" style={{ fontSize: 11.5 }}>{p.slug}</div>
                  </div>
                  <Button
                    variant={p.enabled ? "outline" : "ghost"}
                    size="sm"
                    disabled={!p.enabled || triggering === p.slug}
                    onClick={() => triggerPipeline(p.slug)}
                  >
                    <Play size={12} /> {triggering === p.slug ? "Starting..." : p.enabled ? "Run" : "Paused"}
                  </Button>
                </div>
              ))}
            </div>
          )}
          <div className="dash-quick-links">
            <button type="button" className="dash-quick-link" onClick={() => onNavigate("secrets")}>
              <KeyRound size={13} />
              <span>{secretCount} Secrets</span>
            </button>
            <button type="button" className="dash-quick-link" onClick={() => onNavigate("artifacts")}>
              <Archive size={13} />
              <span>{artifactCount} Artifacts</span>
            </button>
            <button type="button" className="dash-quick-link" onClick={() => onNavigate("runners")}>
              <Server size={13} />
              <span>{runners.length} Runners</span>
            </button>
          </div>
        </Card>
      </div>
    </>
  );
}
