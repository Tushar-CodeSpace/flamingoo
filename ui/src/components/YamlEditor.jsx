import React, { useEffect, useImperativeHandle, useMemo, useRef, useState } from "react";
import { autocompletion, closeBrackets, closeBracketsKeymap, completionKeymap } from "@codemirror/autocomplete";
import { defaultKeymap, history, historyKeymap, indentWithTab } from "@codemirror/commands";
import { yaml as yamlLang } from "@codemirror/lang-yaml";
import {
  bracketMatching,
  defaultHighlightStyle,
  foldGutter,
  foldKeymap,
  HighlightStyle,
  indentOnInput,
  syntaxHighlighting
} from "@codemirror/language";
import { highlightSelectionMatches, openSearchPanel, search, searchKeymap } from "@codemirror/search";
import { Compartment, EditorState, StateEffect, StateField } from "@codemirror/state";
import {
  Decoration,
  drawSelection,
  EditorView,
  highlightActiveLine,
  highlightActiveLineGutter,
  highlightSpecialChars,
  keymap,
  lineNumbers
} from "@codemirror/view";
import { tags } from "@lezer/highlight";
import { AlertCircle, Download, FileCode2, Maximize2, Minimize2, Search, WrapText } from "lucide-react";
import { Button, CopyButton, Tooltip } from "./ui/index.jsx";

const FLAMINGOO_COMPLETIONS = [
  { label: "schema_version: 1", type: "keyword", info: "Workflow schema version" },
  { label: "name", type: "property", info: "Human-readable pipeline name" },
  { label: "description", type: "property", info: "Optional pipeline description" },
  { label: "on", type: "keyword", info: "Trigger configuration (manual, schedule, webhook)" },
  { label: "manual", type: "property", info: "Manual UI/API/CLI trigger" },
  { label: "schedule", type: "property", info: "UTC cron schedule triggers" },
  { label: "webhook", type: "property", info: "HMAC-SHA256 webhook trigger" },
  { label: "concurrency", type: "keyword", info: "Concurrency group and cancel_in_progress" },
  { label: "cancel_in_progress", type: "property", info: "Cancel superseded runs in group" },
  { label: "max_parallel", type: "property", info: "Max concurrent runs in group" },
  { label: "env", type: "keyword", info: "Environment variable map" },
  { label: "jobs", type: "keyword", info: "DAG job definitions" },
  { label: "runs_on", type: "property", info: "Required runner labels" },
  { label: "executor", type: "property", info: "shell or docker" },
  { label: "image", type: "property", info: "Docker container image" },
  { label: "image_pull_timeout_seconds", type: "property", info: "Timeout for docker image pull" },
  { label: "needs", type: "property", info: "Upstream job IDs for DAG ordering" },
  { label: "outputs", type: "property", info: "Job outputs exposed via needs.<job>.outputs.<key>" },
  { label: "if", type: "property", info: "Condition expression (success(), failure(), always())" },
  { label: "timeout_seconds", type: "property", info: "Step or job timeout in seconds" },
  { label: "secrets", type: "property", info: "Allowlisted secret names to inject" },
  { label: "working_dir", type: "property", info: "Relative subdirectory inside workspace" },
  { label: "artifacts", type: "property", info: "Artifact upload/download configuration" },
  { label: "steps", type: "keyword", info: "Sequential job steps" },
  { label: "run", type: "property", info: "Shell script command" },
  { label: "uses", type: "property", info: "GitHub Action module or local composite path" },
  { label: "with", type: "property", info: "Input map passed to uses: action" },
  { label: "continue_on_error", type: "property", info: "Continue subsequent steps on failure" },
  { label: "RUNNER_OUTPUT", type: "variable", info: "Output file path for key=value step outputs" },
  { label: "GITHUB_OUTPUT", type: "variable", info: "GitHub Actions-compatible alias for RUNNER_OUTPUT" },
  { label: "steps.<id>.outputs.<key>", type: "variable", info: "Read an output from an earlier step" },
  { label: "needs.<job>.outputs.<key>", type: "variable", info: "Read an output from an upstream job" },
  { label: "actions/checkout@v4", type: "constant", info: "Clone git repository into workspace" },
  { label: "actions/cache@v4", type: "constant", info: "Restore cached paths by key" },
  { label: "actions/upload-artifact@v4", type: "constant", info: "Stage build artifacts" },
  { label: "actions/download-artifact@v4", type: "constant", info: "Restore staged artifacts" },
  { label: "actions/setup-node@v4", type: "constant", info: "Verify Node.js / npm runtime" },
  { label: "dtolnay/rust-toolchain@stable", type: "constant", info: "Verify Rust toolchain" }
];

function flamingooAutocomplete(context) {
  const word = context.matchBefore(/[\w/@.-]+/);
  if (!word || (word.from === word.to && !context.explicit)) {
    return null;
  }
  return {
    from: word.from,
    options: FLAMINGOO_COMPLETIONS,
    validFor: /[\w/@.-]+/
  };
}

const yamlHighlight = HighlightStyle.define([
  { tag: [tags.propertyName, tags.attributeName], color: "var(--syn-key)", fontWeight: "500" },
  { tag: [tags.string, tags.special(tags.string)], color: "var(--syn-string)" },
  { tag: [tags.number, tags.integer, tags.float], color: "var(--syn-number)" },
  { tag: [tags.bool, tags.atom, tags.null], color: "var(--syn-bool)", fontWeight: "600" },
  { tag: tags.comment, color: "var(--syn-comment)", fontStyle: "italic" },
  { tag: tags.punctuation, color: "var(--muted-foreground)" }
]);

const vscodeTheme = EditorView.theme({
  "&": {
    color: "var(--code-text)",
    backgroundColor: "var(--code-bg)",
    fontSize: "12.5px",
    fontFamily: "var(--font-mono)",
    height: "100%"
  },
  ".cm-scroller": {
    overflow: "auto",
    lineHeight: "1.6",
    fontFamily: "var(--font-mono)"
  },
  ".cm-content": {
    padding: "10px 0",
    caretColor: "var(--primary)"
  },
  ".cm-gutters": {
    backgroundColor: "var(--code-header)",
    color: "var(--code-gutter)",
    borderRight: "1px solid var(--border)",
    minWidth: "46px"
  },
  ".cm-activeLineGutter": {
    backgroundColor: "var(--accent)",
    color: "var(--foreground)",
    fontWeight: "600"
  },
  ".cm-activeLine": {
    backgroundColor: "var(--editor-active-line)"
  },
  ".cm-selectionBackground, ::selection": {
    backgroundColor: "var(--editor-selection) !important"
  },
  ".cm-cursor": {
    borderLeftColor: "var(--primary)",
    borderLeftWidth: "2px"
  },
  ".cm-tooltip": {
    backgroundColor: "var(--popover)",
    color: "var(--foreground)",
    border: "1px solid var(--border-strong)",
    borderRadius: "8px",
    boxShadow: "var(--shadow-md)",
    overflow: "hidden"
  },
  ".cm-tooltip-autocomplete ul li": {
    padding: "4px 10px",
    fontSize: "12px"
  },
  ".cm-tooltip-autocomplete ul li[aria-selected]": {
    backgroundColor: "var(--primary-soft)",
    color: "var(--foreground)"
  },
  ".cm-panels": {
    backgroundColor: "var(--code-header)",
    color: "var(--foreground)",
    borderBottom: "1px solid var(--border)"
  },
  ".cm-panels input, .cm-panels button": {
    backgroundColor: "var(--card)",
    color: "var(--foreground)",
    border: "1px solid var(--border)",
    borderRadius: "5px",
    padding: "2px 7px",
    fontSize: "12px"
  },
  ".cm-foldGutter .cm-gutterElement": {
    padding: "0 4px",
    color: "var(--code-gutter)"
  },
  ".cm-error-line": {
    backgroundColor: "var(--destructive-soft)",
    boxShadow: "inset 3px 0 0 var(--destructive)"
  }
});

const setErrorLineEffect = StateEffect.define();

const errorLineField = StateField.define({
  create() {
    return Decoration.none;
  },
  update(decorations, tr) {
    for (const eff of tr.effects) {
      if (eff.is(setErrorLineEffect)) {
        const lineNum = eff.value;
        if (!lineNum || lineNum < 1 || lineNum > tr.state.doc.lines) {
          return Decoration.none;
        }
        const line = tr.state.doc.line(lineNum);
        return Decoration.set([
          Decoration.line({ class: "cm-error-line" }).range(line.from)
        ]);
      }
    }
    return decorations.map(tr.changes);
  },
  provide: (field) => EditorView.decorations.from(field)
});

function parseErrorLocation(errorText) {
  if (!errorText) return null;
  const match = /line\s+(\d+)(?:\s+column\s+(\d+))?/i.exec(errorText);
  if (!match) return null;
  return {
    line: Number(match[1]),
    col: match[2] ? Number(match[2]) : 1
  };
}

const YamlEditor = React.forwardRef(function YamlEditor(
  {
    value,
    onChange,
    filename = "workflow.yaml",
    dirty = false,
    onSave,
    error = "",
    expanded = false,
    onToggleExpand,
    toolbarExtra = null,
    fillHeight = false
  },
  ref
) {
  const hostRef = useRef(null);
  const viewRef = useRef(null);
  const wrapCompartmentRef = useRef(new Compartment());
  const onChangeRef = useRef(onChange);
  const onSaveRef = useRef(onSave);
  const [cursor, setCursor] = useState({ line: 1, col: 1 });
  const [lineCount, setLineCount] = useState(() => (value || "").split("\n").length);
  const [wordWrap, setWordWrap] = useState(false);

  const errorLoc = useMemo(() => parseErrorLocation(error), [error]);

  onChangeRef.current = onChange;
  onSaveRef.current = onSave;

  function jumpToLocation(lineNum, colNum = 1) {
    const view = viewRef.current;
    if (!view || !lineNum) return;
    const clampedLine = Math.max(1, Math.min(lineNum, view.state.doc.lines));
    const line = view.state.doc.line(clampedLine);
    const pos = Math.min(line.to, line.from + Math.max(0, colNum - 1));
    view.dispatch({
      selection: { anchor: pos },
      effects: EditorView.scrollIntoView(pos, { y: "center" })
    });
    view.focus();
  }

  useImperativeHandle(ref, () => ({
    insertSnippet(snippet) {
      const view = viewRef.current;
      if (!view) return;
      const { from, to } = view.state.selection.main;
      const prefix = from > 0 && view.state.doc.sliceString(from - 1, from) !== "\n" ? "\n" : "";
      const text = `${prefix}${snippet}\n`;
      view.dispatch({
        changes: { from, to, insert: text },
        selection: { anchor: from + text.length }
      });
      view.focus();
    },
    jumpToLine(lineNum, colNum = 1) {
      jumpToLocation(lineNum, colNum);
    },
    focus() {
      viewRef.current?.focus();
    }
  }));

  useEffect(() => {
    if (!hostRef.current) return undefined;

    const saveKeymap = keymap.of([
      {
        key: "Mod-s",
        run: () => {
          onSaveRef.current?.();
          return true;
        }
      }
    ]);

    const state = EditorState.create({
      doc: value || "",
      extensions: [
        lineNumbers(),
        highlightActiveLineGutter(),
        highlightSpecialChars(),
        history(),
        foldGutter(),
        drawSelection(),
        EditorState.allowMultipleSelections.of(true),
        indentOnInput(),
        bracketMatching(),
        closeBrackets(),
        autocompletion({ override: [flamingooAutocomplete] }),
        highlightActiveLine(),
        highlightSelectionMatches(),
        search({ top: true }),
        syntaxHighlighting(yamlHighlight, { fallback: true }),
        syntaxHighlighting(defaultHighlightStyle, { fallback: true }),
        yamlLang(),
        vscodeTheme,
        errorLineField,
        wrapCompartmentRef.current.of(wordWrap ? EditorView.lineWrapping : []),
        saveKeymap,
        keymap.of([
          indentWithTab,
          ...closeBracketsKeymap,
          ...defaultKeymap,
          ...searchKeymap,
          ...historyKeymap,
          ...foldKeymap,
          ...completionKeymap
        ]),
        EditorState.tabSize.of(2),
        EditorView.updateListener.of((update) => {
          if (update.docChanged) {
            const next = update.state.doc.toString();
            setLineCount(update.state.doc.lines);
            onChangeRef.current?.(next);
          }
          if (update.selectionSet || update.docChanged) {
            const head = update.state.selection.main.head;
            const line = update.state.doc.lineAt(head);
            setCursor({ line: line.number, col: head - line.from + 1 });
          }
        })
      ]
    });

    const view = new EditorView({ state, parent: hostRef.current });
    viewRef.current = view;
    return () => {
      view.destroy();
      viewRef.current = null;
    };
  }, []);

  // Sync external updates (file upload, switching pipeline) without breaking cursor history.
  useEffect(() => {
    const view = viewRef.current;
    if (!view) return;
    const current = view.state.doc.toString();
    if (value !== current) {
      view.dispatch({
        changes: { from: 0, to: current.length, insert: value || "" }
      });
      setLineCount(view.state.doc.lines);
    }
  }, [value]);

  // Toggle soft word wrapping without recreating the editor instance.
  useEffect(() => {
    const view = viewRef.current;
    if (!view) return;
    view.dispatch({
      effects: wrapCompartmentRef.current.reconfigure(
        wordWrap ? EditorView.lineWrapping : []
      )
    });
  }, [wordWrap]);

  // Highlight offending line reported by backend YAML validation.
  useEffect(() => {
    const view = viewRef.current;
    if (!view) return;
    view.dispatch({
      effects: setErrorLineEffect.of(errorLoc?.line || null)
    });
  }, [errorLoc?.line, value]);

  function downloadYaml() {
    const blob = new Blob([value || ""], { type: "application/x-yaml" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = filename;
    a.click();
    URL.revokeObjectURL(url);
  }

  const byteLen = new Blob([value || ""]).size;
  const overLimit = byteLen > 262144;

  return (
    <div className={`vscode-editor ${expanded ? "expanded" : ""} ${fillHeight ? "fill-height" : ""}`}>
      <div className="vscode-tabbar">
        <div className="row" style={{ gap: 0, minWidth: 0 }}>
          <div className="vscode-tab active">
            <FileCode2 size={13} style={{ color: "var(--primary)" }} />
            <span className="mono truncate">{filename}</span>
            {dirty ? (
              <Tooltip content="Unsaved changes" side="bottom">
                <span className="vscode-dirty-dot" aria-label="Unsaved changes" />
              </Tooltip>
            ) : null}
          </div>
        </div>
        <div className="row" style={{ gap: 6, paddingRight: 8 }}>
          {toolbarExtra}
          <Button
            variant={wordWrap ? "secondary" : "ghost"}
            size="sm"
            iconOnly
            title={wordWrap ? "Disable word wrap" : "Enable word wrap"}
            onClick={() => setWordWrap((v) => !v)}
          >
            <WrapText size={13} />
          </Button>
          <Button
            variant="ghost"
            size="sm"
            iconOnly
            title="Find & Replace (Ctrl+F)"
            onClick={() => viewRef.current && openSearchPanel(viewRef.current)}
          >
            <Search size={13} />
          </Button>
          <CopyButton text={value || ""} label="Copy" />
          <Button variant="ghost" size="sm" iconOnly title="Download YAML" onClick={downloadYaml}>
            <Download size={13} />
          </Button>
          {onToggleExpand ? (
            <Button
              variant="ghost"
              size="sm"
              iconOnly
              title={expanded ? "Exit fullscreen (Esc)" : "Fullscreen editor"}
              onClick={onToggleExpand}
            >
              {expanded ? <Minimize2 size={13} /> : <Maximize2 size={13} />}
            </Button>
          ) : null}
        </div>
      </div>

      <div ref={hostRef} className="vscode-cm-host" />

      {error ? (
        <button
          type="button"
          className={`vscode-diag-bar ${errorLoc ? "clickable" : ""}`}
          onClick={() => errorLoc && jumpToLocation(errorLoc.line, errorLoc.col)}
          title={errorLoc ? `Jump to line ${errorLoc.line}, column ${errorLoc.col}` : undefined}
        >
          <AlertCircle size={13} style={{ flexShrink: 0 }} />
          <span className="mono" style={{ overflowWrap: "anywhere", textAlign: "left" }}>{error}</span>
          {errorLoc ? (
            <span className="vscode-diag-loc mono">
              Ln {errorLoc.line}, Col {errorLoc.col}
            </span>
          ) : null}
        </button>
      ) : null}

      <div className="vscode-statusbar">
        <div className="row" style={{ gap: 12 }}>
          <span>Ln {cursor.line}, Col {cursor.col}</span>
          <span>{lineCount} lines</span>
          <span>Spaces: 2</span>
          <span>UTF-8</span>
        </div>
        <div className="row" style={{ gap: 12 }}>
          <span style={{ color: overLimit ? "var(--status-fail)" : undefined }}>
            {byteLen.toLocaleString()} / 262,144 B
          </span>
          <span>YAML</span>
          <span className="muted">Ctrl+S save · Ctrl+Space suggest</span>
        </div>
      </div>
    </div>
  );
});

export default YamlEditor;
