import React from "react";
import { formatDuration } from "../lib/format.js";
import { Tooltip } from "./ui/index.jsx";

export default function RunSparkline({ runs, onOpenRun }) {
  const recent = (runs || []).slice(0, 28).reverse();
  if (recent.length === 0) {
    return null;
  }

  const succeeded = recent.filter((r) => r.state === "succeeded").length;
  const terminal = recent.filter((r) =>
    ["succeeded", "failed", "timed_out", "cancelled"].includes(r.state)
  ).length;
  const passRate = terminal > 0 ? Math.round((succeeded / terminal) * 100) : 100;

  return (
    <div className="ui-card spark-card">
      <div className="space-between" style={{ marginBottom: 10 }}>
        <div>
          <strong style={{ fontSize: 13 }}>Recent Run Activity</strong>
          <div className="muted" style={{ fontSize: 11.5 }}>
            Last {recent.length} executions · click any bar to inspect
          </div>
        </div>
        <div className="row">
          <span className="ui-code-pill">{passRate}% pass rate</span>
        </div>
      </div>
      <div className="spark-bars" role="list">
        {recent.map((r) => {
          const dur = formatDuration(r.started_at || r.queued_at, r.finished_at);
          const color =
            r.state === "succeeded"
              ? "var(--status-ok)"
              : r.state === "failed" || r.state === "timed_out"
                ? "var(--status-fail)"
                : r.state === "running" || r.state === "cancelling"
                  ? "var(--status-run)"
                  : r.state === "queued"
                    ? "var(--status-warn)"
                    : "var(--status-skip)";
          const start = r.started_at ? Date.parse(r.started_at) : 0;
          const end = r.finished_at ? Date.parse(r.finished_at) : Date.now();
          const secs = start ? Math.max(2, (end - start) / 1000) : 8;
          const pct = Math.min(100, Math.max(24, Math.round(Math.log10(secs + 2) * 44)));
          return (
            <Tooltip
              key={r.id}
              side="top"
              delay={60}
              content={`#${r.run_number} · ${r.state} · ${dur} · ${r.trigger_type}`}
            >
              <button
                type="button"
                className="spark-bar"
                style={{ height: `${pct}%`, background: color, width: "100%" }}
                aria-label={`Run ${r.run_number}, ${r.state}, ${dur}`}
                onClick={() => onOpenRun(r.id)}
              />
            </Tooltip>
          );
        })}
      </div>
    </div>
  );
}
