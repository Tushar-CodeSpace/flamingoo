import React, { useCallback, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";

/**
 * shadcn/ui-style accessible Tooltip rendered in a portal so overflow-hidden
 * sidebars, cards, and tables never clip hover text.
 */
export default function Tooltip({ content, side = "top", delay = 140, children }) {
  const [open, setOpen] = useState(false);
  const [pos, setPos] = useState({ top: 0, left: 0, side });
  const triggerRef = useRef(null);
  const timerRef = useRef(null);

  const computePos = useCallback(() => {
    const el = triggerRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    const gap = 8;
    const vw = window.innerWidth;
    const vh = window.innerHeight;

    let actualSide = side;
    if (side === "top" && rect.top < 44) actualSide = "bottom";
    if (side === "bottom" && vh - rect.bottom < 44) actualSide = "top";
    if (side === "right" && vw - rect.right < 140) actualSide = "bottom";

    let top = rect.top - gap;
    let left = rect.left + rect.width / 2;
    if (actualSide === "bottom") {
      top = rect.bottom + gap;
    } else if (actualSide === "right") {
      top = rect.top + rect.height / 2;
      left = rect.right + gap;
    } else if (actualSide === "left") {
      top = rect.top + rect.height / 2;
      left = rect.left - gap;
    }

    left = Math.max(12, Math.min(vw - 12, left));
    top = Math.max(12, Math.min(vh - 12, top));
    setPos({ top, left, side: actualSide });
  }, [side]);

  const show = useCallback(() => {
    if (!content) return;
    clearTimeout(timerRef.current);
    timerRef.current = setTimeout(() => {
      computePos();
      setOpen(true);
    }, delay);
  }, [content, computePos, delay]);

  const hide = useCallback(() => {
    clearTimeout(timerRef.current);
    setOpen(false);
  }, []);

  useEffect(() => {
    if (!open) return undefined;
    const onScroll = () => setOpen(false);
    window.addEventListener("scroll", onScroll, true);
    window.addEventListener("resize", onScroll);
    return () => {
      window.removeEventListener("scroll", onScroll, true);
      window.removeEventListener("resize", onScroll);
    };
  }, [open]);

  useEffect(() => () => clearTimeout(timerRef.current), []);

  if (!content) {
    return children;
  }

  return (
    <span
      ref={triggerRef}
      className="ui-tooltip-trigger"
      onMouseEnter={show}
      onMouseLeave={hide}
      onFocus={show}
      onBlur={hide}
    >
      {children}
      {open
        ? createPortal(
            <div
              role="tooltip"
              className={`ui-tooltip ui-tooltip-${pos.side}`}
              style={{ top: pos.top, left: pos.left }}
            >
              {content}
            </div>,
            document.body
          )
        : null}
    </span>
  );
}
