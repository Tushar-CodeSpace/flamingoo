# Security Policy

## Supported Versions

`flamingoo` is currently in pre-v1 design phase. Security fixes apply to the `main` branch and the latest tagged release once published.

## Reporting a Vulnerability

Do **not** open a public GitHub issue for security vulnerabilities.

Instead, report vulnerabilities via GitHub Private Vulnerability Reporting on this repository (Security tab -> Advisories -> Report a vulnerability).

Include:
- Affected component (`flamingoo-core`, `flamingood`, `flamingoo-cli`, or `ui/`).
- Reproduction steps or proof of concept.
- Potential impact (secret exposure, command injection, path traversal, auth bypass, privilege escalation).

Initial acknowledgment target is within 72 hours.

## Core Security Boundaries

Refer to `ARCHITECTURE.md` Section 9 for the full threat model. High-sensitivity areas include:
- Secret encryption at rest (`XChaCha20-Poly1305`) and external master key handling.
- Streaming secret redaction prior to log persistence or SSE emission.
- Constant-time HMAC-SHA256 webhook verification and bearer token comparison.
- Process-group termination and `/proc/<pid>/stat` start-time validation during crash recovery.
- Workspace and artifact tar extraction path traversal protection.
- Authentication, CSRF checks, and SQLite query parameterization.
