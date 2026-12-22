import React, { useEffect, useMemo, useRef, useState } from "react";
import {
  Blocks,
  CheckCircle2,
  Edit3,
  GitBranch,
  LayoutGrid,
  List,
  Maximize2,
  Minimize2,
  PanelRightClose,
  PanelRightOpen,
  PauseCircle,
  Play,
  Plus,
  Power,
  Search,
  Trash2,
  Upload,
  X
} from "lucide-react";
import { apiRequest } from "../api/client.js";
import DagCanvas from "../components/DagCanvas.jsx";
import YamlEditor from "../components/YamlEditor.jsx";
import { Alert, Badge, Button, Card, CardHeader, EmptyState, StatCard, Tooltip } from "../components/ui/index.jsx";
import { useToast } from "../components/ui/Toast.jsx";
import { formatRelativeTime } from "../lib/format.js";

const ACTION_MODULES = [
  {
    label: "actions/checkout@v4",
    snippet: `      - id: checkout
        name: Checkout repository
        uses: actions/checkout@v4
        with:
          repository: owner/repo
          ref: main
          fetch-depth: "1"`
  },
  {
    label: "actions/cache@v4",
    snippet: `      - id: cache
        name: Restore cache
        uses: actions/cache@v4
        with:
          key: deps-v1
          path: target`
  },
  {
    label: "actions/upload-artifact@v4",
    snippet: `      - id: upload
        name: Stage artifact
        uses: actions/upload-artifact@v4
        with:
          name: build-output
          path: dist`
  },
  {
    label: "actions/download-artifact@v4",
    snippet: `      - id: download
        name: Restore artifact
        uses: actions/download-artifact@v4
        with:
          name: build-output
          path: dist`
  },
  {
    label: "actions/setup-node@v4",
    snippet: `      - id: node
        name: Check Node.js
        uses: actions/setup-node@v4
        with:
          node-version: "20"`
  },
  {
    label: "dtolnay/rust-toolchain@stable",
    snippet: `      - id: rust
        name: Check Rust toolchain
        uses: dtolnay/rust-toolchain@stable
        with:
          toolchain: stable`
  },
  {
    label: "ansible/ssh-exec@v1",
    snippet: `      - id: ssh_exec
        name: Run command over SSH
        uses: ansible/ssh-exec@v1
        with:
          host: 10.0.0.10
          user: ubuntu
          port: "22"
          key_secret: SSH_PRIVATE_KEY
          command: |
            uname -a
            uptime`
  },
  {
    label: "ansible/ssh-copy@v1",
    snippet: `      - id: ssh_copy
        name: Copy file over SCP
        uses: ansible/ssh-copy@v1
        with:
          host: 10.0.0.10
          user: ubuntu
          key_secret: SSH_PRIVATE_KEY
          src: ./dist/app
          dest: /opt/app/`
  },
  {
    label: "ansible/ping@v1",
    snippet: `      - id: ping_host
        name: Ansible ping host
        uses: ansible/ping@v1
        with:
          host: 10.0.0.10
          user: ubuntu
          key_secret: SSH_PRIVATE_KEY`
  },
  {
    label: "ansible/apt@v1",
    snippet: `      - id: install_pkg
        name: Install package via Ansible apt
        uses: ansible/apt@v1
        with:
          host: 10.0.0.10
          user: ubuntu
          key_secret: SSH_PRIVATE_KEY
          become: "true"
          name: nginx
          state: present
          update_cache: "true"`
  },
  {
    label: "ansible/systemd@v1",
    snippet: `      - id: restart_svc
        name: Restart service via Ansible systemd
        uses: ansible/systemd@v1
        with:
          host: 10.0.0.10
          user: ubuntu
          key_secret: SSH_PRIVATE_KEY
          become: "true"
          name: nginx
          state: restarted
          enabled: "true"`
  },
  {
    label: "ansible/module@v1",
    snippet: `      - id: ansible_mod
        name: Run pre-loaded Ansible module
        uses: ansible/module@v1
        with:
          host: 10.0.0.10
          user: ubuntu
          password_secret: SSH_PASSWORD
          become: "true"
          module: ansible.builtin.file
          args: path=/opt/app state=directory mode=0755`
  },
  {
    label: "ansible/playbook@v1",
    snippet: `      - id: run_playbook
        name: Run Ansible playbook
        uses: ansible/playbook@v1
        with:
          host: 10.0.0.10
          user: ubuntu
          key_secret: SSH_PRIVATE_KEY
          become: "true"
          playbook: |
            - hosts: targets
              tasks:
                - name: Ensure curl is installed
                  ansible.builtin.apt:
                    name: curl
                    state: present`
  },
  {
    label: "Local composite action (./...)",
    snippet: `      - id: custom_action
        name: Run local composite action
        uses: ./.flamingoo/actions/my-action
        with:
          greeting: hello`
  }
];

const SAMPLE_YAML = `schema_version: 1
name: hello-world
on:
  manual:
    enabled: true
jobs:
  greet:
    runs_on: [self-hosted, linux, shell]
    steps:
      - id: say_hi
        name: Say hello
        run: echo "hello from flamingoo"
`;

export default function PipelinesPage({ onOpenRun }) {
  const [items, setItems] = useState([]);
  const [search, setSearch] = useState("");
  const [viewMode, setViewMode] = useState("cards");
  const [showEditor, setShowEditor] = useState(false);
  const [editingSlug, setEditingSlug] = useState(null);
  const [slug, setSlug] = useState("hello-world");
  const [yaml, setYaml] = useState(SAMPLE_YAML);
  const [savedYaml, setSavedYaml] = useState(SAMPLE_YAML);
  const [editorExpanded, setEditorExpanded] = useState(false);
  const [showDagPane, setShowDagPane] = useState(true);
  const [validation, setValidation] = useState(null);
  const [validating, setValidating] = useState(false);
  const [error, setError] = useState("");
  const fileRef = useRef(null);
  const editorRef = useRef(null);
  const toast = useToast();

  // Lock page scroll and allow Escape to exit fullscreen editor studio mode.
  useEffect(() => {
    if (!showEditor || !editorExpanded) {
      return undefined;
    }
    const prevOverflow = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    function onKeyDown(ev) {
      if (ev.key === "Escape") {
        // Let CodeMirror close its search panel first if one is open.
        const searchPanel = document.querySelector(".cm-search");
        if (searchPanel) {
          return;
        }
        setEditorExpanded(false);
      }
    }
    window.addEventListener("keydown", onKeyDown);
    return () => {
      document.body.style.overflow = prevOverflow;
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [showEditor, editorExpanded]);

  // Live debounced validation & DAG preview while typing.
  useEffect(() => {
    if (!showEditor || !yaml.trim()) {
      return undefined;
    }
    const timer = setTimeout(async () => {
      setValidating(true);
      try {
        const res = await apiRequest("/pipelines/validate", {
          method: "POST",
          body: { yaml_source: yaml }
        });
        setValidation(res);
        setError("");
      } catch (err) {
        setValidation(null);
        setError(err.message);
      } finally {
        setValidating(false);
      }
    }, 600);
    return () => clearTimeout(timer);
  }, [showEditor, yaml]);

  async function load() {
    const data = await apiRequest("/pipelines");
    setItems(data.items || []);
  }

  useEffect(() => {
    load().catch((e) => setError(e.message));
  }, []);

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase();
    if (!q) return items;
    return items.filter(
      (p) =>
        p.slug.toLowerCase().includes(q) ||
        p.name.toLowerCase().includes(q)
    );
  }, [items, search]);

  function openCreate() {
    setEditingSlug(null);
    setSlug("hello-world");
    setYaml(SAMPLE_YAML);
    setSavedYaml(SAMPLE_YAML);
    setValidation(null);
    setError("");
    setShowDagPane(true);
    setShowEditor(true);
  }

  async function openEdit(pipeSlug) {
    setError("");
    setValidation(null);
    try {
      const detail = await apiRequest(`/pipelines/${pipeSlug}`);
      const src = detail.yaml_source || "";
      setEditingSlug(detail.slug);
      setSlug(detail.slug);
      setYaml(src);
      setSavedYaml(src);
      setValidation({
        content_hash: detail.content_hash,
        dag_plan: detail.dag_plan
      });
      setShowDagPane(true);
      setShowEditor(true);
    } catch (err) {
      setError(err.message);
    }
  }

  async function handleFileUpload(e) {
    const file = e.target.files?.[0];
    if (!file) {
      return;
    }
    const content = await file.text();
    setYaml(content);
    if (!editingSlug) {
      const derived = file.name.replace(/\.(ya?ml)$/i, "").replace(/[^a-zA-Z0-9_-]/g, "-");
      if (derived) {
        setSlug(derived.toLowerCase());
      }
    }
    setValidation(null);
    toast.push(`Loaded ${file.name}`, "info", "YAML imported");
    e.target.value = "";
  }

  async function validateYaml() {
    setError("");
    try {
      const res = await apiRequest("/pipelines/validate", {
        method: "POST",
        body: { yaml_source: yaml }
      });
      setValidation(res);
      toast.push(`${res.dag_plan.topo_order.length} jobs across ${res.dag_plan.layers.length} layers`, "ok", "Workflow valid");
    } catch (err) {
      setValidation(null);
      setError(err.message);
    }
  }

  async function savePipeline(e) {
    if (e && e.preventDefault) {
      e.preventDefault();
    }
    setError("");
    try {
      if (editingSlug) {
        await apiRequest(`/pipelines/${editingSlug}`, {
          method: "PUT",
          body: { yaml_source: yaml }
        });
        toast.push(`Saved new version of ${editingSlug}`, "ok", "Pipeline updated");
      } else {
        await apiRequest("/pipelines", {
          method: "POST",
          body: { slug, yaml_source: yaml, enabled: true }
        });
        toast.push(`Created ${slug}`, "ok", "Pipeline saved");
      }
      setEditorExpanded(false);
      setShowEditor(false);
      await load();
    } catch (err) {
      setError(err.message);
    }
  }

  async function toggleEnabled(p) {
    setError("");
    try {
      await apiRequest(`/pipelines/${p.slug}`, {
        method: "PATCH",
        body: { enabled: !p.enabled }
      });
      toast.push(`${p.slug} ${!p.enabled ? "enabled" : "paused"}`, "info");
      await load();
    } catch (err) {
      setError(err.message);
    }
  }

  async function removePipeline(p) {
    setError("");
    try {
      await apiRequest(`/pipelines/${p.slug}?force=true`, { method: "DELETE" });
      toast.push(`Deleted ${p.slug}`, "info");
      await load();
    } catch (err) {
      setError(err.message);
    }
  }

  async function triggerRun(pipeSlug) {
    setError("");
    try {
      const run = await apiRequest(`/pipelines/${pipeSlug}/runs`, {
        method: "POST",
        body: { ref_name: "main", priority: 50 }
      });
      toast.push(`Run #${run.run_number} queued`, "ok", pipeSlug);
      if (onOpenRun && run?.id) {
        onOpenRun(run.id);
      }
    } catch (err) {
      setError(err.message);
      toast.push(err.message, "error", "Trigger failed");
    }
  }

  const enabledCount = items.filter((p) => p.enabled).length;

  return (
    <>
      <div className="page-header">
        <div>
          <h2 className="page-title">Pipelines</h2>
          <p className="page-subtitle">Define, upload, validate, and run YAML DAG workflows.</p>
        </div>
        <div className="row">
          <div style={{ position: "relative" }}>
            <Search
              size={13}
              className="muted"
              style={{ position: "absolute", left: 10, top: "50%", transform: "translateY(-50%)", pointerEvents: "none" }}
            />
            <input
              className="ui-input"
              style={{ paddingLeft: 30, width: 190 }}
              placeholder="Filter pipelines..."
              value={search}
              onChange={(e) => setSearch(e.target.value)}
            />
          </div>
          <div className="tabs-list">
            <Tooltip content="Card view" side="bottom">
              <button
                type="button"
                className={`tab-trigger ${viewMode === "cards" ? "active" : ""}`}
                onClick={() => setViewMode("cards")}
                aria-label="Card view"
              >
                <LayoutGrid size={13} />
              </button>
            </Tooltip>
            <Tooltip content="Table view" side="bottom">
              <button
                type="button"
                className={`tab-trigger ${viewMode === "table" ? "active" : ""}`}
                onClick={() => setViewMode("table")}
                aria-label="Table view"
              >
                <List size={13} />
              </button>
            </Tooltip>
          </div>
          <Button variant="default" onClick={openCreate}>
            <Plus size={15} />
            New Pipeline
          </Button>
        </div>
      </div>

      <div className="stats-grid">
        <StatCard label="Total Pipelines" value={items.length} icon={GitBranch} tone="primary" />
        <StatCard label="Enabled" value={enabledCount} icon={CheckCircle2} tone="ok" />
        <StatCard label="Paused" value={items.length - enabledCount} icon={PauseCircle} />
      </div>

      {!showEditor ? (
        <Alert variant="error" onDismiss={() => setError("")}>{error}</Alert>
      ) : null}

      {showEditor ? (
        <form
          onSubmit={savePipeline}
          className={editorExpanded ? "editor-fullscreen-overlay" : "editor-inline-shell"}
        >
          <Card className={editorExpanded ? "editor-fullscreen-card" : undefined}>
            <CardHeader
              title={editingSlug ? `Edit Pipeline: ${editingSlug}` : "Create Pipeline"}
              subtitle={
                validating
                  ? "Validating workflow..."
                  : validation
                    ? `${validation.dag_plan.topo_order.length} jobs across ${validation.dag_plan.layers.length} layers`
                    : "Paste YAML or upload a .yaml / .yml workflow file."
              }
              right={
                <div className="row" style={{ gap: 6, flexWrap: "wrap" }}>
                  <input
                    className="ui-input mono"
                    style={{ width: 180, height: 32 }}
                    type="text"
                    value={slug}
                    onChange={(e) => setSlug(e.target.value)}
                    placeholder="pipeline-slug"
                    disabled={Boolean(editingSlug)}
                    required
                  />
                  <input
                    ref={fileRef}
                    type="file"
                    accept=".yaml,.yml"
                    style={{ display: "none" }}
                    onChange={handleFileUpload}
                  />
                  <Button variant="outline" size="sm" onClick={() => fileRef.current?.click()}>
                    <Upload size={13} /> Upload
                  </Button>
                  <Button variant="secondary" size="sm" onClick={validateYaml}>
                    <CheckCircle2 size={13} /> Validate
                  </Button>
                  <Button
                    variant="outline"
                    size="sm"
                    iconOnly
                    title={showDagPane ? "Hide DAG preview" : "Show DAG preview"}
                    onClick={() => setShowDagPane((v) => !v)}
                  >
                    {showDagPane ? <PanelRightClose size={14} /> : <PanelRightOpen size={14} />}
                  </Button>
                  <Button
                    variant="outline"
                    size="sm"
                    iconOnly
                    title={editorExpanded ? "Exit fullscreen (Esc)" : "Open fullscreen editor"}
                    onClick={() => setEditorExpanded((v) => !v)}
                  >
                    {editorExpanded ? <Minimize2 size={14} /> : <Maximize2 size={14} />}
                  </Button>
                  <Button variant="default" size="sm" type="submit">
                    {editingSlug ? "Save Version" : "Save"}
                  </Button>
                  <Button
                    variant="ghost"
                    size="sm"
                    iconOnly
                    title="Close editor"
                    onClick={() => {
                      setEditorExpanded(false);
                      setShowEditor(false);
                    }}
                  >
                    <X size={15} />
                  </Button>
                </div>
              }
            />
            <div className={editorExpanded ? "editor-fullscreen-body" : "ui-card-pad"}>
              <div
                className={`editor-split ${showDagPane ? "" : "single-pane"} ${editorExpanded ? "is-fullscreen" : ""}`}
              >
                <div className="editor-code-col">
                  <YamlEditor
                    ref={editorRef}
                    value={yaml}
                    onChange={(next) => setYaml(next)}
                    filename={`${slug || "workflow"}.yaml`}
                    dirty={yaml !== savedYaml}
                    onSave={() => savePipeline()}
                    error={error}
                    expanded={editorExpanded}
                    fillHeight={editorExpanded}
                    onToggleExpand={() => setEditorExpanded((v) => !v)}
                    toolbarExtra={
                      <div className="row" style={{ gap: 5 }}>
                        <Blocks size={13} className="muted" />
                        <select
                          className="ui-select"
                          style={{ height: 26, fontSize: 11.5, padding: "0 6px" }}
                          defaultValue=""
                          onChange={(e) => {
                            const found = ACTION_MODULES.find((m) => m.label === e.target.value);
                            if (found) {
                              editorRef.current?.insertSnippet(found.snippet);
                              toast.push(`Inserted ${found.label} at cursor`, "info", "Action module added");
                            }
                            e.target.value = "";
                          }}
                        >
                          <option value="">Insert action...</option>
                          {ACTION_MODULES.map((m) => (
                            <option key={m.label} value={m.label}>
                              {m.label}
                            </option>
                          ))}
                        </select>
                      </div>
                    }
                  />
                </div>

                {showDagPane ? (
                  <div className="editor-dag-col">
                    <div className="space-between">
                      <strong style={{ fontSize: 12.5 }}>DAG Preview</strong>
                      {validation ? (
                        <div className="row">
                          <Badge variant="ok" dot>valid</Badge>
                          <span className="ui-code-pill">
                            {validation.dag_plan.topo_order.length} jobs
                          </span>
                          <span className="ui-code-pill">
                            {validation.content_hash.slice(0, 8)}
                          </span>
                        </div>
                      ) : (
                        <span className="muted" style={{ fontSize: 12 }}>
                          {validating ? "Validating..." : "Live preview"}
                        </span>
                      )}
                    </div>
                    <Card className={editorExpanded ? "editor-dag-card-fill" : undefined} style={{ overflow: "hidden" }}>
                      <DagCanvas
                        dagPlan={validation?.dag_plan}
                        jobRuns={[]}
                        showMinimap
                        expanded={editorExpanded}
                      />
                    </Card>
                  </div>
                ) : null}
              </div>
            </div>
          </Card>
        </form>
      ) : null}

      {filtered.length === 0 ? (
        <Card>
          <EmptyState
            icon={GitBranch}
            title={items.length === 0 ? "No pipelines yet" : "No matching pipelines"}
            description="Create a workflow inline or upload an existing flamingoo YAML file to get started."
            action={
              <Button variant="default" onClick={openCreate}>
                <Plus size={14} /> New Pipeline
              </Button>
            }
          />
        </Card>
      ) : viewMode === "cards" ? (
        <div className="pipeline-grid">
          {filtered.map((p) => (
            <Card key={p.id} className="pipeline-card">
              <div className="space-between" style={{ alignItems: "flex-start" }}>
                <div style={{ minWidth: 0 }}>
                  <div className="mono" style={{ fontWeight: 700, fontSize: 14 }}>{p.slug}</div>
                  <div className="muted truncate" style={{ fontSize: 12.5 }}>{p.name}</div>
                </div>
                <Badge status={p.enabled ? "online" : "offline"} dot>
                  {p.enabled ? "enabled" : "paused"}
                </Badge>
              </div>
              <div className="row">
                <span className="ui-code-pill">v{p.current_version}</span>
                <span className="muted mono" style={{ fontSize: 11 }}>
                  updated {formatRelativeTime(p.updated_at)}
                </span>
              </div>
              <div className="ui-separator" />
              <div className="space-between">
                <Button
                  variant="default"
                  size="sm"
                  disabled={!p.enabled}
                  onClick={() => triggerRun(p.slug)}
                >
                  <Play size={12} /> Run
                </Button>
                <div className="row">
                  <Button variant="outline" size="sm" onClick={() => openEdit(p.slug)}>
                    <Edit3 size={12} /> Edit
                  </Button>
                  <Button variant="outline" size="sm" iconOnly title={p.enabled ? "Pause" : "Enable"} onClick={() => toggleEnabled(p)}>
                    <Power size={13} />
                  </Button>
                  <Button variant="destructive" size="sm" iconOnly title="Delete" onClick={() => removePipeline(p)}>
                    <Trash2 size={13} />
                  </Button>
                </div>
              </div>
            </Card>
          ))}
        </div>
      ) : (
        <Card style={{ overflow: "hidden" }}>
          <div className="table-wrap">
            <table className="ui-table">
              <thead>
                <tr>
                  <th>Slug</th>
                  <th>Name</th>
                  <th>Version</th>
                  <th>Status</th>
                  <th>Updated</th>
                  <th style={{ textAlign: "right" }}>Actions</th>
                </tr>
              </thead>
              <tbody>
                {filtered.map((p) => (
                  <tr key={p.id}>
                    <td className="mono" style={{ fontWeight: 600 }}>{p.slug}</td>
                    <td>{p.name}</td>
                    <td><span className="ui-code-pill">v{p.current_version}</span></td>
                    <td>
                      <Badge status={p.enabled ? "online" : "offline"} dot>
                        {p.enabled ? "enabled" : "paused"}
                      </Badge>
                    </td>
                    <td className="muted mono" style={{ fontSize: 12 }}>{formatRelativeTime(p.updated_at)}</td>
                    <td>
                      <div className="row" style={{ justifyContent: "flex-end" }}>
                        <Button variant="default" size="sm" disabled={!p.enabled} onClick={() => triggerRun(p.slug)}>
                          <Play size={12} /> Run
                        </Button>
                        <Button variant="outline" size="sm" onClick={() => openEdit(p.slug)}>
                          <Edit3 size={12} /> Edit
                        </Button>
                        <Button variant="outline" size="sm" onClick={() => toggleEnabled(p)}>
                          <Power size={12} /> {p.enabled ? "Pause" : "Enable"}
                        </Button>
                        <Button variant="destructive" size="sm" iconOnly title="Delete" onClick={() => removePipeline(p)}>
                          <Trash2 size={13} />
                        </Button>
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </Card>
      )}
    </>
  );
}
