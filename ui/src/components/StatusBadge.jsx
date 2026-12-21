import React from "react";
import { Badge } from "./ui/index.jsx";

export default function StatusBadge({ status }) {
  const s = (status || "pending").toLowerCase();
  return (
    <Badge status={s} dot>
      {s.replace("_", " ")}
    </Badge>
  );
}
