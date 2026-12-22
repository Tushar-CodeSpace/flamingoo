import React, { useMemo } from "react";
import {
  Background,
  Controls,
  Handle,
  MiniMap,
  Position,
  ReactFlow
} from "@xyflow/react";
import "@xyflow/react/dist/style.css";
import StatusBadge from "./StatusBadge.jsx";

function JobNode({ data }) {
  const classes = `job-node ${data.state} ${data.selected ? "selected" : ""}`;
  return (
    <div className={classes}>
      <Handle
        type="target"
        position={Position.Left}
        style={{ background: "var(--dag-edge)", borderColor: "var(--card)" }}
      />
      <div className="space-between" style={{ marginBottom: 8, flexWrap: "nowrap" }}>
        <strong className="truncate" style={{ fontSize: 12.5 }}>{data.label}</strong>
        <span className="ui-code-pill">{data.executor}</span>
      </div>
      <div className="space-between" style={{ flexWrap: "nowrap" }}>
        <StatusBadge status={data.state} />
        <span className="muted mono" style={{ fontSize: 11 }}>
          {data.stepsTotal > 0 ? `${data.stepsDone}/${data.stepsTotal}` : "-"}
        </span>
      </div>
      <Handle
        type="source"
        position={Position.Right}
        style={{ background: "var(--dag-edge)", borderColor: "var(--card)" }}
      />
    </div>
  );
}

const nodeTypes = { job: JobNode };

export default function DagCanvas({
  dagPlan,
  jobRuns,
  selectedJobId,
  onSelectJob,
  expanded = false,
  showMinimap = false
}) {
  const { nodes, edges } = useMemo(() => {
    if (!dagPlan || !dagPlan.layers) {
      return { nodes: [], edges: [] };
    }
    const byKey = new Map();
    for (const jr of jobRuns || []) {
      byKey.set(jr.job_key, jr);
    }

    const builtNodes = [];
    dagPlan.layers.forEach((layer, layerIdx) => {
      layer.forEach((jobKey, rowIdx) => {
        const jr = byKey.get(jobKey);
        const steps = jr?.steps || [];
        const stepsDone = steps.filter((s) =>
          ["succeeded", "failed", "skipped", "cancelled", "timed_out"].includes(s.state)
        ).length;
        builtNodes.push({
          id: jobKey,
          type: "job",
          position: { x: layerIdx * 276 + 24, y: rowIdx * 116 + 24 },
          data: {
            label: jr?.display_name || jobKey,
            executor: jr?.executor_kind || "shell",
            state: jr?.state || "blocked",
            stepsDone,
            stepsTotal: steps.length,
            selected: jr?.id && jr.id === selectedJobId,
            jobRunId: jr?.id || null
          }
        });
      });
    });

    const builtEdges = [];
    const deps = dagPlan.dependencies || {};
    for (const [target, sources] of Object.entries(deps)) {
      for (const source of sources || []) {
        const srcState = byKey.get(source)?.state;
        const tgtState = byKey.get(target)?.state;
        const animated = srcState === "running" || tgtState === "queued";
        builtEdges.push({
          id: `${source}->${target}`,
          source,
          target,
          type: "smoothstep",
          animated,
          style: {
            stroke:
              srcState === "succeeded"
                ? "var(--status-ok)"
                : srcState === "running"
                  ? "var(--status-run)"
                  : tgtState === "skipped"
                    ? "var(--border-strong)"
                    : "var(--dag-edge)",
            strokeWidth: 2
          }
        });
      }
    }
    return { nodes: builtNodes, edges: builtEdges };
  }, [dagPlan, jobRuns, selectedJobId]);

  return (
    <div className={`dag-box ${expanded ? "expanded" : ""}`}>
      <ReactFlow
        nodes={nodes}
        edges={edges}
        nodeTypes={nodeTypes}
        nodesDraggable={false}
        nodesConnectable={false}
        fitView
        fitViewOptions={{ padding: 0.24 }}
        onNodeClick={(_, node) => {
          if (node.data?.jobRunId && onSelectJob) {
            onSelectJob(node.data.jobRunId);
          }
        }}
      >
        <Background color="var(--dag-grid)" gap={20} size={1.1} />
        <Controls showInteractive={false} />
        {showMinimap && nodes.length > 1 ? (
          <MiniMap
            pannable
            zoomable
            nodeColor={(n) => {
              const s = n.data?.state;
              if (s === "succeeded") return "#34d399";
              if (s === "running" || s === "assigned") return "#60a5fa";
              if (s === "failed" || s === "timed_out") return "#f87171";
              if (s === "queued" || s === "cancelling") return "#fbbf24";
              return "#71717a";
            }}
          />
        ) : null}
      </ReactFlow>
    </div>
  );
}
