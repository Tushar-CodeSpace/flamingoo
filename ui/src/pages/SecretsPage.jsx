import React, { useEffect, useState } from "react";
import { KeyRound, Plus, ShieldCheck, Trash2 } from "lucide-react";
import { apiRequest } from "../api/client.js";
import { Alert, Button, Card, CardHeader, EmptyState, StatCard } from "../components/ui/index.jsx";

export default function SecretsPage() {
  const [items, setItems] = useState([]);
  const [name, setName] = useState("");
  const [value, setValue] = useState("");
  const [error, setError] = useState("");
  const [warning, setWarning] = useState("");

  async function load() {
    const data = await apiRequest("/secrets");
    setItems(data.items || []);
  }

  useEffect(() => {
    load().catch((e) => setError(e.message));
  }, []);

  async function upsert(e) {
    e.preventDefault();
    setError("");
    setWarning("");
    try {
      const res = await apiRequest("/secrets", {
        method: "PUT",
        body: { scope: "global", name, value }
      });
      setName("");
      setValue("");
      if (res.warning) {
        setWarning(res.warning);
      }
      await load();
    } catch (err) {
      setError(err.message);
    }
  }

  async function remove(id) {
    setError("");
    try {
      await apiRequest(`/secrets/${id}`, { method: "DELETE" });
      await load();
    } catch (err) {
      setError(err.message);
    }
  }

  return (
    <>
      <div className="page-header">
        <div>
          <h2 className="page-title">Secrets</h2>
          <p className="page-subtitle">Encrypted at rest with XChaCha20-Poly1305 and redacted from logs.</p>
        </div>
      </div>

      <div className="stats-grid">
        <StatCard label="Stored Secrets" value={items.length} icon={KeyRound} tone="primary" />
        <StatCard label="Encryption" value="XChaCha20" icon={ShieldCheck} tone="ok" />
      </div>

      <Alert variant="error" onDismiss={() => setError("")}>{error}</Alert>
      <Alert variant="warn" onDismiss={() => setWarning("")}>{warning}</Alert>

      <Card>
        <CardHeader title="Create or Rotate Secret" subtitle="Values are cleared immediately and never echoed back." />
        <form className="ui-card-pad form-grid" onSubmit={upsert}>
          <div>
            <label className="ui-label" htmlFor="sec-name">Name</label>
            <input
              id="sec-name"
              className="ui-input mono"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="API_TOKEN"
              required
            />
          </div>
          <div style={{ gridColumn: "span 2" }}>
            <label className="ui-label" htmlFor="sec-val">Value</label>
            <input
              id="sec-val"
              className="ui-input"
              type="password"
              value={value}
              onChange={(e) => setValue(e.target.value)}
              placeholder="Minimum 6 bytes (8+ recommended)"
              required
            />
          </div>
          <div>
            <Button variant="default" type="submit" style={{ width: "100%" }}>
              <Plus size={14} /> Save Secret
            </Button>
          </div>
        </form>
      </Card>

      <Card style={{ overflow: "hidden" }}>
        {items.length === 0 ? (
          <EmptyState
            icon={KeyRound}
            title="No secrets stored"
            description="Add encrypted secrets above and allowlist them under jobs.<id>.secrets in your YAML."
          />
        ) : (
          <div className="table-wrap">
            <table className="ui-table">
              <thead>
                <tr>
                  <th>Name</th>
                  <th>Scope</th>
                  <th>Key Version</th>
                  <th>Updated</th>
                  <th style={{ textAlign: "right" }}>Delete</th>
                </tr>
              </thead>
              <tbody>
                {items.map((s) => (
                  <tr key={s.id}>
                    <td className="mono" style={{ fontWeight: 600 }}>{s.name}</td>
                    <td><span className="ui-code-pill">{s.scope}</span></td>
                    <td><span className="ui-code-pill">v{s.key_version}</span></td>
                    <td className="muted mono" style={{ fontSize: 12 }}>{s.updated_at}</td>
                    <td style={{ textAlign: "right" }}>
                      <Button variant="destructive" size="sm" onClick={() => remove(s.id)}>
                        <Trash2 size={12} /> Delete
                      </Button>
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
