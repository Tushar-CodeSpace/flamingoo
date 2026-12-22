import React, { useEffect, useMemo, useRef, useState } from "react";
import { Clock, Maximize2, Minimize2, Terminal, WrapText } from "lucide-react";
import { openEventStream } from "../api/client.js";
import { formatLogTime } from "../lib/format.js";
import { Badge, Button, Card, CopyButton, EmptyState } from "./ui/index.jsx";

function renderRedacted(text) {
  const str = String(text ?? "");
  if (!str.includes("[REDACTED]")) {
    return str;
  }
  const parts = str.split("[REDACTED]");
  const nodes = [];
  parts.forEach((part, idx) => {
    if (part) nodes.push(part);
    if (idx < parts.length - 1) {
      nodes.push(
        <span key={`red-${idx}`} className="redacted-token">
          [REDACTED]
        </span>
      );
    }
  });
  return nodes;
}

export default function LogViewer({
  jobRunId,
  jobKey,
  steps = [],
  expanded = false,
  onToggleExpand
}) {
  const [lines, setLines] = useState([]);
  const [streamFilter, setStreamFilter] = useState("all");
  const [stepFilter, setStepFilter] = useState("all");
  const [search, setSearch] = useState("");
  const [autoScroll, setAutoScroll] = useState(true);
  const [showTime, setShowTime] = useState(false);
  const [wrap, setWrap] = useState(true);
  const [eof, setEof] = useState(false);
  const boxRef = useRef(null);

  useEffect(() => {
    setLines([]);
    setEof(false);
    setStepFilter("all");
    if (!jobRunId) {
      return undefined;
    }

    const es = openEventStream(`/job-runs/${jobRunId}/logs/stream?from_seq=1`, {
      log: (entry) => {
        setLines((prev) => {
          if (prev.length > 0 && prev[prev.length - 1].seq >= entry.seq) {
            return prev;
          }
          return [...prev, entry];
        });
      },
      eof: () => {
        setEof(true);
        es.close();
      }
    });

    return () => {
      es.close();
    };
  }, [jobRunId]);

  useEffect(() => {
    if (autoScroll && boxRef.current) {
      boxRef.current.scrollTop = boxRef.current.scrollHeight;
    }
  }, [lines, autoScroll]);

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase();
    return lines.filter((l) => {
      if (streamFilter !== "all" && l.stream !== streamFilter) {
        return false;
      }
      if (stepFilter !== "all" && l.step_id !== stepFilter) {
        return false;
      }
      if (q && !String(l.text || "").toLowerCase().includes(q)) {
        return false;
      }
      return true;
    });
  }, [lines, streamFilter, stepFilter, search]);

  if (!jobRunId) {
    return (
      <Card>
        <EmptyState
          icon={Terminal}
          title="No job selected"
          description="Click any job node in the DAG above to inspect its live redacted output."
        />
      </Card>
    );
  }

  return (
    <Card style={{ overflow: "hidden" }}>
      <div className="terminal-toolbar">
        <div className="row">
          <Terminal size={14} className="muted" />
          <strong className="mono" style={{ fontSize: 12 }}>{jobKey || jobRunId}</strong>
          <Badge variant={eof ? "ok" : "run"} dot>
            {eof ? "completed" : "live"}
          </Badge>
          <span className="muted mono" style={{ fontSize: 11 }}>
            {filtered.length}/{lines.length} lines
          </span>
        </div>
        <div className="row">
          <select
            className="ui-select"
            style={{ height: 29, fontSize: 12 }}
            value={streamFilter}
            onChange={(e) => setStreamFilter(e.target.value)}
          >
            <option value="all">All streams</option>
            <option value="stdout">stdout</option>
            <option value="stderr">stderr</option>
            <option value="system">system</option>
          </select>
          <input
            className="ui-input"
            style={{ height: 29, width: 155, fontSize: 12 }}
            type="text"
            placeholder="Search output..."
            value={search}
            onChange={(e) => setSearch(e.target.value)}
          />
          <Button
            variant={showTime ? "secondary" : "outline"}
            size="sm"
            iconOnly
            title="Toggle timestamps"
            onClick={() => setShowTime((v) => !v)}
          >
            <Clock size={13} />
          </Button>
          <Button
            variant={wrap ? "secondary" : "outline"}
            size="sm"
            iconOnly
            title="Toggle word wrap"
            onClick={() => setWrap((v) => !v)}
          >
            <WrapText size={13} />
          </Button>
          <label className="row muted" style={{ fontSize: 12, gap: 5, cursor: "pointer" }}>
            <input
              type="checkbox"
              checked={autoScroll}
              onChange={(e) => setAutoScroll(e.target.checked)}
            />
            Follow
          </label>
          <CopyButton text={filtered.map((l) => l.text).join("\n")} />
          {onToggleExpand ? (
            <Button
              variant="outline"
              size="sm"
              iconOnly
              onClick={onToggleExpand}
              title={expanded ? "Restore log height" : "Expand log height"}
            >
              {expanded ? <Minimize2 size={13} /> : <Maximize2 size={13} />}
            </Button>
          ) : null}
        </div>
      </div>

      {steps.length > 0 ? (
        <div className="step-strip">
          <button
            type="button"
            className={`step-chip ${stepFilter === "all" ? "active" : ""}`}
            onClick={() => setStepFilter("all")}
          >
            all steps
          </button>
          {steps.map((s) => {
            const dotClass =
              s.state === "succeeded"
                ? "dot ok"
                : s.state === "running"
                  ? "dot run"
                  : s.state === "failed" || s.state === "timed_out"
                    ? "dot fail"
                    : "dot";
            return (
              <button
                key={s.id}
                type="button"
                className={`step-chip ${stepFilter === s.step_id ? "active" : ""}`}
                onClick={() => setStepFilter(s.step_id)}
              >
                <span className={dotClass} />
                <span>{s.step_id}</span>
                {s.exit_code !== null && s.exit_code !== undefined ? (
                  <span className="muted">({s.exit_code})</span>
                ) : null}
              </button>
            );
          })}
        </div>
      ) : null}

      <div className={`log-box ${expanded ? "expanded" : ""} ${wrap ? "" : "nowrap"}`} ref={boxRef}>
        {filtered.length === 0 ? (
          <div className="muted" style={{ padding: 20, textAlign: "center" }}>
            Waiting for log output...
          </div>
        ) : (
          filtered.map((l) => (
            <div key={l.seq} className={`log-line ${l.stream || "stdout"}`}>
              <span className="log-seq">{l.seq}</span>
              {showTime ? (
                <span className="muted mono" style={{ fontSize: 11, flexShrink: 0 }}>
                  {formatLogTime(l.timestamp_ms)}
                </span>
              ) : null}
              {l.step_id && stepFilter === "all" ? (
                <span className="ui-code-pill">{l.step_id}</span>
              ) : null}
              <span style={{ minWidth: 0 }}>{renderRedacted(l.text)}</span>
            </div>
          ))
        )}
      </div>
    </Card>
  );
}
