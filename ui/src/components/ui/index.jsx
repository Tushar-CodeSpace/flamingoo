import React, { useState } from "react";
import { Check, Copy, Moon, Sun } from "lucide-react";
import Tooltip from "./Tooltip.jsx";

export { Tooltip };

function cx(...parts) {
  return parts.filter(Boolean).join(" ");
}

export function Button({
  variant = "outline",
  size = "md",
  iconOnly = false,
  className = "",
  type = "button",
  title,
  tooltipSide = "top",
  children,
  ...props
}) {
  const btn = (
    <button
      type={type}
      className={cx(
        "ui-btn",
        `ui-btn-${variant}`,
        size === "sm" && "ui-btn-sm",
        iconOnly && "ui-btn-icon",
        className
      )}
      {...props}
    >
      {children}
    </button>
  );
  if (title) {
    return (
      <Tooltip content={title} side={tooltipSide}>
        {btn}
      </Tooltip>
    );
  }
  return btn;
}

export function Card({ className = "", padded = false, children, ...props }) {
  return (
    <div className={cx("ui-card", padded && "ui-card-pad", className)} {...props}>
      {children}
    </div>
  );
}

export function CardHeader({ title, subtitle, right }) {
  return (
    <div className="ui-card-header">
      <div style={{ minWidth: 0 }}>
        <h3 className="ui-card-title">{title}</h3>
        {subtitle ? <div className="muted" style={{ fontSize: 12 }}>{subtitle}</div> : null}
      </div>
      {right ? <div className="row">{right}</div> : null}
    </div>
  );
}

export function Badge({ status, variant, dot = false, children, className = "" }) {
  const dotClass =
    status === "succeeded" || status === "online" || variant === "ok"
      ? "dot ok"
      : status === "running" || status === "assigned" || status === "busy" || variant === "run"
        ? "dot run"
        : status === "queued" || status === "cancelling" || status === "draining" || variant === "warn"
          ? "dot warn"
          : status === "failed" || status === "timed_out" || status === "offline" || status === "disabled" || variant === "fail"
            ? "dot fail"
            : "dot";
  return (
    <span
      className={cx(
        "ui-badge",
        status && `status-${status}`,
        variant && `variant-${variant}`,
        className
      )}
    >
      {dot ? <span className={dotClass} /> : null}
      {children}
    </span>
  );
}

export function StatCard({ label, value, hint, icon: Icon, tone = "" }) {
  return (
    <Card className={cx("stat-card", tone && `tone-${tone}`)}>
      <div style={{ minWidth: 0 }}>
        <div className="stat-label">{label}</div>
        <div className="stat-value">{value}</div>
        {hint ? <div className="stat-hint">{hint}</div> : null}
      </div>
      {Icon ? (
        <div className="stat-icon">
          <Icon size={17} />
        </div>
      ) : null}
    </Card>
  );
}

export function Alert({ variant = "error", children, onDismiss }) {
  if (!children) {
    return null;
  }
  return (
    <div className={cx("ui-alert", `ui-alert-${variant}`)} role="alert">
      <div style={{ flex: 1, minWidth: 0 }}>{children}</div>
      {onDismiss ? (
        <Button variant="ghost" size="sm" onClick={onDismiss} aria-label="Dismiss">
          Dismiss
        </Button>
      ) : null}
    </div>
  );
}

export function EmptyState({ icon: Icon, title, description, action }) {
  return (
    <div className="empty-state">
      {Icon ? (
        <div className="empty-icon">
          <Icon size={18} />
        </div>
      ) : null}
      <strong style={{ color: "var(--foreground)", fontSize: 13.5 }}>{title}</strong>
      {description ? <span style={{ maxWidth: 360, fontSize: 12.5 }}>{description}</span> : null}
      {action ? <div style={{ marginTop: 6 }}>{action}</div> : null}
    </div>
  );
}

export function CopyButton({ text, label = "Copy", size = "sm" }) {
  const [copied, setCopied] = useState(false);

  async function handleCopy() {
    try {
      await navigator.clipboard.writeText(String(text || ""));
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch {
      // Clipboard unavailable.
    }
  }

  return (
    <Button variant="outline" size={size} onClick={handleCopy}>
      {copied ? <Check size={13} /> : <Copy size={13} />}
      <span>{copied ? "Copied" : label}</span>
    </Button>
  );
}

export function ThemeToggle({ theme, onToggle }) {
  return (
    <Button
      variant="outline"
      iconOnly
      onClick={onToggle}
      aria-label={`Switch to ${theme === "dark" ? "light" : "dark"} theme`}
      title={`Switch to ${theme === "dark" ? "light" : "dark"} theme`}
    >
      {theme === "dark" ? <Sun size={15} /> : <Moon size={15} />}
    </Button>
  );
}
