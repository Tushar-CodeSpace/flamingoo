import React from "react";

export default function BrandMark({ size = 26 }) {
  return (
    <svg width={size} height={size} viewBox="0 0 32 32" fill="none" aria-hidden="true" style={{ flexShrink: 0 }}>
      <rect width="32" height="32" rx="8" fill="var(--primary)" />
      <path
        d="M17.4 6.8C15.1 9.6 13.7 11.6 13.5 13.8C12.1 12.8 11.4 11.5 11.3 10.1C8.8 12.4 7.8 15.2 8.1 18.2C8.5 22.2 11.8 25.2 16 25.2C20.4 25.2 23.9 21.8 23.9 17.4C23.9 13.2 21.1 9.9 17.4 6.8Z"
        fill="var(--primary-foreground)"
      />
      <path
        d="M16 22.8C14.2 22.8 12.7 21.4 12.7 19.6C12.7 18.1 13.7 16.9 15.2 15.6C15.8 17.1 17.2 17.8 17.8 19.3C18.2 20.4 17.8 22.8 16 22.8Z"
        fill="var(--primary)"
      />
    </svg>
  );
}
