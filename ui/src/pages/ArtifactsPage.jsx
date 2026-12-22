import React, { useEffect, useState } from "react";
import { Archive, Download, FileBox } from "lucide-react";
import { apiRequest } from "../api/client.js";
import { Alert, Card, CopyButton, EmptyState, StatCard } from "../components/ui/index.jsx";

function formatBytes(bytes) {
  if (!bytes) return "0 B";
  const units = ["B", "KB", "MB", "GB"];
  let idx = 0;
  let val = bytes;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx += 1;
  }
  return `${val.toFixed(idx === 0 ? 0 : 1)} ${units[idx]}`;
}

export default function ArtifactsPage() {
  const [items, setItems] = useState([]);
  const [error, setError] = useState("");

  useEffect(() => {
    apiRequest("/artifacts")
      .then((d) => setItems(d.items || []))
      .catch((e) => setError(e.message));
  }, []);

  const totalBytes = items.reduce((s, a) => s + (a.size_bytes || 0), 0);

  return (
    <>
      <div className="page-header">
        <div>
          <h2 className="page-title">Artifacts</h2>
          <p className="page-subtitle">Immutable gzipped build outputs verified by SHA-256 checksum.</p>
        </div>
      </div>

      <div className="stats-grid">
        <StatCard label="Stored Artifacts" value={items.length} icon={Archive} tone="primary" />
        <StatCard label="Total Size" value={formatBytes(totalBytes)} icon={FileBox} />
      </div>

      <Alert variant="error" onDismiss={() => setError("")}>{error}</Alert>

      <Card style={{ overflow: "hidden" }}>
        {items.length === 0 ? (
          <EmptyState
            icon={Archive}
            title="No artifacts yet"
            description="Jobs declaring artifacts.upload will publish verified tar.gz archives here."
          />
        ) : (
          <div className="table-wrap">
            <table className="ui-table">
              <thead>
                <tr>
                  <th>Name</th>
                  <th>Size</th>
                  <th>Files</th>
                  <th>SHA-256</th>
                  <th>Expires</th>
                  <th style={{ textAlign: "right" }}>Download</th>
                </tr>
              </thead>
              <tbody>
                {items.map((a) => (
                  <tr key={a.id}>
                    <td style={{ fontWeight: 600 }}>{a.name}</td>
                    <td className="mono">{formatBytes(a.size_bytes)}</td>
                    <td className="mono">{a.file_count}</td>
                    <td>
                      <div className="row">
                        <span className="ui-code-pill">{a.sha256.slice(0, 12)}</span>
                        <CopyButton text={a.sha256} label="Hash" />
                      </div>
                    </td>
                    <td className="muted mono" style={{ fontSize: 12 }}>{a.expires_at}</td>
                    <td style={{ textAlign: "right" }}>
                      <a href={`/api/v1/artifacts/${a.id}/download`} className="ui-btn ui-btn-outline ui-btn-sm">
                        <Download size={12} /> Download
                      </a>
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
