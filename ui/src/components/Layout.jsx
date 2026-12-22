import React, { useEffect, useState } from "react";
import {
  Activity,
  Archive,
  GitBranch,
  KeyRound,
  LayoutDashboard,
  LogOut,
  Menu,
  PanelLeftClose,
  Search,
  Server,
  X
} from "lucide-react";
import { apiRequest, openEventStream } from "../api/client.js";
import BrandMark from "./BrandMark.jsx";
import CommandPalette from "./ui/CommandPalette.jsx";
import { Button, ThemeToggle, Tooltip } from "./ui/index.jsx";

const NAV = [
  { id: "dashboard", label: "Overview", icon: LayoutDashboard },
  { id: "pipelines", label: "Pipelines", icon: GitBranch },
  { id: "runs", label: "Queue & Runs", icon: Activity },
  { id: "artifacts", label: "Artifacts", icon: Archive },
  { id: "runners", label: "Runners", icon: Server },
  { id: "secrets", label: "Secrets", icon: KeyRound }
];

const TITLES = {
  dashboard: "Overview",
  pipelines: "Pipelines",
  runs: "Queue & Runs",
  artifacts: "Artifacts",
  runners: "Runners",
  secrets: "Secrets"
};

export default function Layout({
  activePage,
  onNavigate,
  onOpenRun,
  user,
  onLogout,
  theme,
  onToggleTheme,
  children
}) {
  const [telemetry, setTelemetry] = useState({ running: 0, queued: 0, runnersOnline: 0 });
  const [version, setVersion] = useState("");
  const [collapsed, setCollapsed] = useState(() => {
    try {
      return localStorage.getItem("flamingoo_sidebar_collapsed") === "true";
    } catch {
      return false;
    }
  });
  const [mobileOpen, setMobileOpen] = useState(false);
  const [paletteOpen, setPaletteOpen] = useState(false);

  useEffect(() => {
    try {
      localStorage.setItem("flamingoo_sidebar_collapsed", String(collapsed));
    } catch {
      // Ignore storage errors.
    }
  }, [collapsed]);

  useEffect(() => {
    function onKeyDown(e) {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setPaletteOpen((v) => !v);
      }
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  useEffect(() => {
    let alive = true;
    async function refresh() {
      try {
        const [runsData, runnersData] = await Promise.all([
          apiRequest("/runs?limit=100"),
          apiRequest("/runners")
        ]);
        if (!alive) {
          return;
        }
        const runs = runsData?.items || [];
        const runners = runnersData?.items || [];
        setTelemetry({
          running: runs.filter((r) => r.state === "running" || r.state === "cancelling").length,
          queued: runs.filter((r) => r.state === "queued").length,
          runnersOnline: runners.filter((r) => r.status === "online" || r.status === "busy").length
        });
      } catch {
        // Ignore transient telemetry failures.
      }
    }
    refresh();
    apiRequest("/healthz")
      .then((h) => {
        if (alive && h?.version) {
          setVersion(h.version);
        }
      })
      .catch(() => {});
    const es = openEventStream("/events/stream", {
      "run.created": () => refresh(),
      "run.state": () => refresh()
    });
    const timer = setInterval(refresh, 8000);
    return () => {
      alive = false;
      es.close();
      clearInterval(timer);
    };
  }, []);

  function navigate(id) {
    onNavigate(id);
    setMobileOpen(false);
  }

  return (
    <div className={`app-shell ${collapsed ? "collapsed" : ""}`}>
      <div
        className={`drawer-scrim ${mobileOpen ? "open" : ""}`}
        onClick={() => setMobileOpen(false)}
      />
      <aside className={`sidebar ${mobileOpen ? "mobile-open" : ""}`}>
        <div className="brand-row">
          {collapsed ? (
            <Tooltip content="Expand sidebar" side="right">
              <button
                type="button"
                className="brand-toggle"
                onClick={() => setCollapsed(false)}
                aria-label="Expand sidebar"
              >
                <BrandMark size={26} />
              </button>
            </Tooltip>
          ) : (
            <>
              <div className="brand-left">
                <BrandMark size={26} />
                <span className="brand-name">flamingoo</span>
              </div>
              <Button
                variant="ghost"
                size="sm"
                iconOnly
                className="desktop-collapse-btn"
                onClick={() => setCollapsed(true)}
                aria-label="Collapse sidebar"
                title="Collapse sidebar"
              >
                <PanelLeftClose size={15} />
              </Button>
            </>
          )}
          <Button
            variant="ghost"
            size="sm"
            iconOnly
            className="mobile-menu-btn"
            onClick={() => setMobileOpen(false)}
            aria-label="Close navigation"
          >
            <X size={16} />
          </Button>
        </div>

        {!collapsed ? <div className="nav-section-label">Workspace</div> : null}
        {NAV.map((item) => {
          const Icon = item.icon;
          const btn = (
            <button
              type="button"
              className={`nav-item ${activePage === item.id ? "active" : ""}`}
              onClick={() => navigate(item.id)}
              aria-label={item.label}
            >
              <Icon size={16} />
              {!collapsed ? <span>{item.label}</span> : null}
            </button>
          );
          return collapsed ? (
            <Tooltip key={item.id} content={item.label} side="right">
              {btn}
            </Tooltip>
          ) : (
            <React.Fragment key={item.id}>{btn}</React.Fragment>
          );
        })}

        {!collapsed ? (
          <div className="sidebar-footer">
            <div className="row" style={{ gap: 6 }}>
              <span className="dot ok" />
              <strong style={{ color: "var(--foreground)", fontSize: 11.5 }}>Controller Ready</strong>
            </div>
            <span className="muted mono" style={{ fontSize: 11 }}>
              {version ? `v${version}` : "flamingoo"} · Ctrl+K palette
            </span>
          </div>
        ) : null}
      </aside>

      <div className="main-pane">
        <header className="topbar">
          <div className="topbar-left">
            <Button
              variant="outline"
              size="sm"
              iconOnly
              className="mobile-menu-btn"
              onClick={() => setMobileOpen(true)}
              aria-label="Open navigation"
            >
              <Menu size={16} />
            </Button>
            <div className="breadcrumb">
              <span className="muted" style={{ fontWeight: 500 }}>flamingoo</span>
              <span className="muted">/</span>
              <span>{TITLES[activePage] || activePage}</span>
            </div>
          </div>

          <div className="telemetry-strip">
            <span className="telemetry-chip">
              <span className={`dot ${telemetry.running > 0 ? "run" : ""}`} />
              {telemetry.running} running
            </span>
            <span className="telemetry-chip">
              <span className={`dot ${telemetry.queued > 0 ? "warn" : ""}`} />
              {telemetry.queued} queued
            </span>
            <span className="telemetry-chip">
              <span className={`dot ${telemetry.runnersOnline > 0 ? "ok" : "fail"}`} />
              {telemetry.runnersOnline} runners
            </span>
          </div>

          <div className="topbar-right">
            <Tooltip content="Open command palette (Ctrl+K)" side="bottom">
              <button
                type="button"
                className="cmd-trigger"
                onClick={() => setPaletteOpen(true)}
                aria-label="Open command palette"
              >
                <span className="row" style={{ gap: 6, flexWrap: "nowrap" }}>
                  <Search size={13} />
                  <span className="cmd-trigger-text">Quick jump...</span>
                </span>
                <kbd className="kbd">Ctrl K</kbd>
              </button>
            </Tooltip>
            <ThemeToggle theme={theme} onToggle={onToggleTheme} />
            <span className="ui-code-pill user-label">{user?.username || "admin"}</span>
            <Button variant="ghost" size="sm" onClick={onLogout} title="Sign out">
              <LogOut size={14} />
              <span className="user-label">Sign out</span>
            </Button>
          </div>
        </header>
        <main className="content">
          <div className="page-container">{children}</div>
        </main>
      </div>

      <CommandPalette
        open={paletteOpen}
        onClose={() => setPaletteOpen(false)}
        onNavigate={navigate}
        onOpenRun={onOpenRun}
        theme={theme}
        onToggleTheme={onToggleTheme}
      />
    </div>
  );
}
