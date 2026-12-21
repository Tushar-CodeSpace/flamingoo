import React, { useState } from "react";
import { apiRequest } from "../api/client.js";
import BrandMark from "../components/BrandMark.jsx";
import { Alert, Button, Card, ThemeToggle } from "../components/ui/index.jsx";

export default function LoginPage({ onAuthenticated, theme, onToggleTheme }) {
  const [username, setUsername] = useState("admin");
  const [password, setPassword] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  async function submit(e) {
    e.preventDefault();
    setError("");
    setBusy(true);
    try {
      const user = await apiRequest("/auth/login", {
        method: "POST",
        body: { username, password }
      });
      onAuthenticated(user);
    } catch (err) {
      setError(err.message);
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="login-wrap">
      <div className="login-theme-corner">
        <ThemeToggle theme={theme} onToggle={onToggleTheme} />
      </div>
      <form onSubmit={submit} style={{ width: "100%", maxWidth: 380 }}>
        <Card className="login-card">
          <div className="row" style={{ gap: 12 }}>
            <BrandMark size={36} />
            <div>
              <div style={{ fontSize: 19, fontWeight: 700, letterSpacing: "-0.03em" }}>flamingoo</div>
              <div className="muted" style={{ fontSize: 12 }}>Local-first automation server</div>
            </div>
          </div>

          <div className="ui-separator" />

          <div>
            <label className="ui-label" htmlFor="login-user">Username</label>
            <input
              id="login-user"
              className="ui-input"
              type="text"
              value={username}
              onChange={(e) => setUsername(e.target.value)}
              placeholder="admin"
              autoComplete="username"
              required
            />
          </div>

          <div>
            <label className="ui-label" htmlFor="login-pass">Password</label>
            <input
              id="login-pass"
              className="ui-input"
              type="password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              placeholder="Enter password"
              autoComplete="current-password"
              required
            />
          </div>

          <Alert variant="error">{error}</Alert>

          <Button
            variant="default"
            type="submit"
            disabled={busy}
            style={{ width: "100%", height: 38 }}
          >
            {busy ? "Signing in..." : "Sign in"}
          </Button>
        </Card>
      </form>
    </div>
  );
}
