import React, { useEffect, useState } from "react";
import { ArrowLeft, Clock, Maximize2, Minimize2, RotateCcw, Square } from "lucide-react";
import { apiRequest } from "../api/client.js";
import DagCanvas from "../components/DagCanvas.jsx";
import LogViewer from "../components/LogViewer.jsx";
import StatusBadge from "../components/StatusBadge.jsx";
import { Alert, Button, Card, CardHeader } from "../components/ui/index.jsx";
import { useToast } from "../components/ui/Toast.jsx";
import { formatDuration } from "../lib/format.js";

export default function RunDetailPage({ runId, onBack, onOpenRun }) {
  const [run, setRun] = useState(null);
  const [selectedJobId, setSelectedJobId] = useState(null);
  const [dagExpanded, setDagExpanded] = useState(false);
  const [logExpanded, setLogExpanded] = useState(false);
  const [nowMs, setNowMs] = useState(Date.now());
  const [error, setError] = useState("");
  const toast = useToast();

  async function load() {
    const data = await apiRequest(`/runs/${runId}`);
    setRun(data);
    setSelectedJobId((prev) => prev || data.job_runs?.[0]?.id || null);
  }

  useEffect(() => {
    load().catch((e) => setError(e.message));
    const timer = setInterval(() => {
      load().catch(() => {});
    }, 2500);
    const clock = setInterval(() => setNowMs(Date.now()), 1000);
    return () => {
      clearInterval(timer);
      clearInterval(clock);
    };
  }, [runId]);

  async function cancelRun() {
    try {
      await apiRequest(`/runs/${runId}/cancel`, { method: "POST", body: {} });
      toast.push("Cancellation requested", "info");
      await load();
    } catch (e) {
      setError(e.message);
    }
  }

  async function rerun() {
    try {
      const next = await apiRequest(`/runs/${runId}/rerun`, { method: "POST", body: {} });
      toast.push(`Queued run #${next.run_number}`, "ok", "Re-run triggered");
      if (next?.id && onOpenRun) {
        onOpenRun(next.id);
      }
    } catch (e) {
      setError(e.message);
    }
  }

  const jobs = run?.job_runs || [];
  const selectedJob = jobs.find((j) => j.id === selectedJobId);
  const isActive = run && ["queued", "running", "cancelling"].includes(run.state);
  const doneJobs = jobs.filter((j) =>
    ["succeeded", "failed", "skipped", "cancelled", "timed_out"].includes(j.state)
  ).length;
  const pct = jobs.length > 0 ? Math.round((doneJobs / jobs.length) * 100) : 0;
  const barClass =
    run?.state === "failed" || run?.state === "timed_out"
      ? "progress-fill failed"
      : isActive
        ? "progress-fill running"
        : "progress-fill";

  return (
    <>
      <div className="page-header">
        <div className="row" style={{ gap: 10 }}>
          <Button variant="outline" size="sm" onClick={onBack}>
            <ArrowLeft size={14} /> Back
          </Button>
          <h2 className="page-title">Run {run ? `#${run.run_number}` : ""}</h2>
          {run ? <StatusBadge status={run.state} /> : null}
          {run?.ref_name ? <span className="ui-code-pill">{run.ref_name}</span> : null}
          {run?.trigger_type ? <span className="ui-code-pill">{run.trigger_type}</span> : null}
          {run ? (
            <span className="ui-code-pill">
              <Clock size={11} />
              {formatDuration(run.started_at || run.queued_at, run.finished_at, nowMs)}
            </span>
          ) : null}
        </div>
        <div className="row">
          {isActive ? (
            <Button variant="destructive" size="sm" onClick={cancelRun}>
              <Square size={12} /> Cancel
            </Button>
          ) : null}
          <Button variant="outline" size="sm" onClick={rerun}>
            <RotateCcw size={13} /> Re-run
          </Button>
        </div>
      </div>

      {run ? (
        <div className="progress-track" title={`${doneJobs}/${jobs.length} jobs complete (${pct}%)`}>
          <div className={barClass} style={{ width: `${Math.max(isActive ? 18 : 0, pct)}%` }} />
        </div>
      ) : null}

      <Alert variant="error" onDismiss={() => setError("")}>{error}</Alert>

      <Card style={{ overflow: "hidden" }}>
        <CardHeader
          title="Execution Graph"
          subtitle={`${doneJobs}/${jobs.length} jobs finished · click any node to stream its output`}
          right={
            <Button
              variant="outline"
              size="sm"
              iconOnly
              onClick={() => setDagExpanded((v) => !v)}
              title={dagExpanded ? "Restore graph height" : "Expand graph height"}
            >
              {dagExpanded ? <Minimize2 size={13} /> : <Maximize2 size={13} />}
            </Button>
          }
        />
        <DagCanvas
          dagPlan={run?.dag_plan}
          jobRuns={jobs}
          selectedJobId={selectedJobId}
          onSelectJob={setSelectedJobId}
          expanded={dagExpanded}
          showMinimap
        />
      </Card>

      <LogViewer
        jobRunId={selectedJobId}
        jobKey={selectedJob?.job_key}
        steps={selectedJob?.steps || []}
        expanded={logExpanded}
        onToggleExpand={() => setLogExpanded((v) => !v)}
      />
    </>
  );
}
