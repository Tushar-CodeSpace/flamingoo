import React, { useEffect, useState } from "react";
import { apiRequest } from "./api/client.js";
import Layout from "./components/Layout.jsx";
import { ToastProvider } from "./components/ui/Toast.jsx";
import ArtifactsPage from "./pages/ArtifactsPage.jsx";
import DashboardPage from "./pages/DashboardPage.jsx";
import LoginPage from "./pages/LoginPage.jsx";
import PipelinesPage from "./pages/PipelinesPage.jsx";
import RunDetailPage from "./pages/RunDetailPage.jsx";
import RunnersPage from "./pages/RunnersPage.jsx";
import RunsPage from "./pages/RunsPage.jsx";
import SecretsPage from "./pages/SecretsPage.jsx";

function getInitialTheme() {
  try {
    const saved = localStorage.getItem("flamingoo_theme");
    if (saved === "light" || saved === "dark") {
      return saved;
    }
    if (window.matchMedia && window.matchMedia("(prefers-color-scheme: light)").matches) {
      return "light";
    }
  } catch {
    // Ignore storage access errors.
  }
  return "dark";
}

function parseRoute(pathname) {
  const clean = (pathname || "/").replace(/\/+$/, "") || "/";
  if (clean === "/" || clean === "/dashboard") {
    return { page: "dashboard", runId: null };
  }
  if (clean === "/pipelines") {
    return { page: "pipelines", runId: null };
  }
  if (clean === "/runs") {
    return { page: "runs", runId: null };
  }
  const runMatch = clean.match(/^\/runs\/([^/]+)$/);
  if (runMatch) {
    return { page: "run-detail", runId: decodeURIComponent(runMatch[1]) };
  }
  if (clean === "/artifacts") {
    return { page: "artifacts", runId: null };
  }
  if (clean === "/runners") {
    return { page: "runners", runId: null };
  }
  if (clean === "/secrets") {
    return { page: "secrets", runId: null };
  }
  return { page: "pipelines", runId: null };
}

function routeToPath(page, runId) {
  if (page === "run-detail" && runId) {
    return `/runs/${encodeURIComponent(runId)}`;
  }
  if (["dashboard", "runs", "artifacts", "runners", "secrets", "pipelines"].includes(page)) {
    return page === "dashboard" ? "/" : `/${page}`;
  }
  return "/";
}

export default function App() {
  const initialRoute = parseRoute(window.location.pathname);
  const [user, setUser] = useState(null);
  const [checked, setChecked] = useState(false);
  const [page, setPage] = useState(initialRoute.page);
  const [selectedRunId, setSelectedRunId] = useState(initialRoute.runId);
  const [theme, setTheme] = useState(getInitialTheme);

  useEffect(() => {
    function onPopState() {
      const next = parseRoute(window.location.pathname);
      setPage(next.page);
      setSelectedRunId(next.runId);
    }
    window.addEventListener("popstate", onPopState);
    return () => window.removeEventListener("popstate", onPopState);
  }, []);

  useEffect(() => {
    document.documentElement.setAttribute("data-theme", theme);
    try {
      localStorage.setItem("flamingoo_theme", theme);
    } catch {
      // Ignore storage access errors.
    }
  }, [theme]);

  useEffect(() => {
    apiRequest("/auth/me")
      .then((u) => setUser(u))
      .catch(() => setUser(null))
      .finally(() => setChecked(true));
  }, []);

  function navigate(nextPage, runId = null) {
    setPage(nextPage);
    setSelectedRunId(runId);
    const target = routeToPath(nextPage, runId);
    if (window.location.pathname !== target) {
      window.history.pushState({}, "", target);
    }
  }

  function toggleTheme() {
    setTheme((prev) => (prev === "dark" ? "light" : "dark"));
  }

  async function logout() {
    await apiRequest("/auth/logout", { method: "POST" }).catch(() => {});
    setUser(null);
  }

  function openRun(id) {
    navigate("run-detail", id);
  }

  return (
    <ToastProvider>
      {!checked ? (
        <div className="login-wrap muted">Loading...</div>
      ) : !user ? (
        <LoginPage
          onAuthenticated={(u) => setUser(u)}
          theme={theme}
          onToggleTheme={toggleTheme}
        />
      ) : (
        <Layout
          activePage={page === "run-detail" ? "runs" : page}
          onNavigate={(p) => navigate(p)}
          onOpenRun={openRun}
          user={user}
          onLogout={logout}
          theme={theme}
          onToggleTheme={toggleTheme}
        >
          {page === "runs" ? (
            <RunsPage onOpenRun={openRun} />
          ) : page === "run-detail" && selectedRunId ? (
            <RunDetailPage
              runId={selectedRunId}
              onBack={() => navigate("runs")}
              onOpenRun={openRun}
            />
          ) : page === "artifacts" ? (
            <ArtifactsPage />
          ) : page === "runners" ? (
            <RunnersPage />
          ) : page === "secrets" ? (
            <SecretsPage />
          ) : page === "pipelines" ? (
            <PipelinesPage onOpenRun={openRun} />
          ) : (
            <DashboardPage onNavigate={(p) => navigate(p)} onOpenRun={openRun} />
          )}
        </Layout>
      )}
    </ToastProvider>
  );
}
