import React, { useEffect, useMemo, useRef, useState } from "react";
import {
  Activity,
  Archive,
  GitBranch,
  KeyRound,
  LayoutDashboard,
  Moon,
  Play,
  Search,
  Server,
  Sun
} from "lucide-react";
import { apiRequest } from "../../api/client.js";
import { useToast } from "./Toast.jsx";

export default function CommandPalette({ open, onClose, onNavigate, onOpenRun, theme, onToggleTheme }) {
  const [query, setQuery] = useState("");
  const [pipelines, setPipelines] = useState([]);
  const [runs, setRuns] = useState([]);
  const [activeIdx, setActiveIdx] = useState(0);
  const inputRef = useRef(null);
  const toast = useToast();

  useEffect(() => {
    if (!open) {
      return;
    }
    setQuery("");
    setActiveIdx(0);
    setTimeout(() => inputRef.current?.focus(), 10);
    Promise.all([
      apiRequest("/pipelines").catch(() => ({ items: [] })),
      apiRequest("/runs?limit=8").catch(() => ({ items: [] }))
    ]).then(([p, r]) => {
      setPipelines(p.items || []);
      setRuns(r.items || []);
    });
  }, [open]);

  const commands = useMemo(() => {
    const base = [
      { id: "nav-dashboard", group: "Navigate", label: "Overview Dashboard", icon: LayoutDashboard, run: () => onNavigate("dashboard") },
      { id: "nav-pipelines", group: "Navigate", label: "Pipelines", icon: GitBranch, run: () => onNavigate("pipelines") },
      { id: "nav-runs", group: "Navigate", label: "Queue & Runs", icon: Activity, run: () => onNavigate("runs") },
      { id: "nav-artifacts", group: "Navigate", label: "Artifacts", icon: Archive, run: () => onNavigate("artifacts") },
      { id: "nav-runners", group: "Navigate", label: "Runners", icon: Server, run: () => onNavigate("runners") },
      { id: "nav-secrets", group: "Navigate", label: "Secrets", icon: KeyRound, run: () => onNavigate("secrets") },
      {
        id: "theme",
        group: "Preferences",
        label: `Switch to ${theme === "dark" ? "light" : "dark"} theme`,
        icon: theme === "dark" ? Sun : Moon,
        run: onToggleTheme
      }
    ];

    const pipeCmds = pipelines
      .filter((p) => p.enabled)
      .map((p) => ({
        id: `run-${p.slug}`,
        group: "Trigger Pipeline",
        label: `Run ${p.slug}`,
        hint: `v${p.current_version}`,
        icon: Play,
        run: async () => {
          try {
            const created = await apiRequest(`/pipelines/${p.slug}/runs`, {
              method: "POST",
              body: { ref_name: "main", priority: 50 }
            });
            toast.push(`Triggered run #${created.run_number}`, "ok", p.slug);
            onOpenRun(created.id);
          } catch (err) {
            toast.push(err.message, "error", "Trigger failed");
          }
        }
      }));

    const runCmds = runs.map((r) => ({
      id: `open-run-${r.id}`,
      group: "Recent Runs",
      label: `Run #${r.run_number}`,
      hint: r.state,
      icon: Activity,
      run: () => onOpenRun(r.id)
    }));

    const all = [...base, ...pipeCmds, ...runCmds];
    const q = query.trim().toLowerCase();
    if (!q) {
      return all;
    }
    return all.filter(
      (c) =>
        c.label.toLowerCase().includes(q) ||
        c.group.toLowerCase().includes(q) ||
        String(c.hint || "").toLowerCase().includes(q)
    );
  }, [pipelines, runs, query, theme, onNavigate, onOpenRun, onToggleTheme, toast]);

  useEffect(() => {
    setActiveIdx(0);
  }, [query]);

  useEffect(() => {
    if (!open) {
      return undefined;
    }
    function onKey(e) {
      if (e.key === "Escape") {
        e.preventDefault();
        onClose();
      } else if (e.key === "ArrowDown") {
        e.preventDefault();
        setActiveIdx((i) => (commands.length ? (i + 1) % commands.length : 0));
      } else if (e.key === "ArrowUp") {
        e.preventDefault();
        setActiveIdx((i) => (commands.length ? (i - 1 + commands.length) % commands.length : 0));
      } else if (e.key === "Enter" && commands[activeIdx]) {
        e.preventDefault();
        commands[activeIdx].run();
        onClose();
      }
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, commands, activeIdx, onClose]);

  if (!open) {
    return null;
  }

  return (
    <div className="cmd-backdrop" onClick={onClose}>
      <div className="cmd-dialog" onClick={(e) => e.stopPropagation()} role="dialog" aria-modal="true">
        <div className="cmd-input-row">
          <Search size={15} className="muted" />
          <input
            ref={inputRef}
            className="cmd-input"
            placeholder="Jump to page, trigger pipeline, or open run..."
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
          <kbd className="kbd">Esc</kbd>
        </div>
        <div className="cmd-list">
          {commands.length === 0 ? (
            <div className="muted" style={{ padding: "24px 12px", textAlign: "center" }}>
              No matching commands.
            </div>
          ) : (
            commands.map((cmd, idx) => {
              const Icon = cmd.icon;
              return (
                <button
                  key={cmd.id}
                  type="button"
                  className={`cmd-item ${idx === activeIdx ? "active" : ""}`}
                  onMouseEnter={() => setActiveIdx(idx)}
                  onClick={() => {
                    cmd.run();
                    onClose();
                  }}
                >
                  <div className="row" style={{ gap: 9 }}>
                    <Icon size={14} className="muted" />
                    <span>{cmd.label}</span>
                  </div>
                  <div className="row" style={{ gap: 6 }}>
                    {cmd.hint ? <span className="ui-code-pill">{cmd.hint}</span> : null}
                    <span className="muted" style={{ fontSize: 11 }}>{cmd.group}</span>
                  </div>
                </button>
              );
            })
          )}
        </div>
      </div>
    </div>
  );
}
