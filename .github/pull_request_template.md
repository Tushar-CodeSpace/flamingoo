## Summary

<!-- Describe what this PR changes and why. Keep changes scoped to the relevant crate(s) or docs. -->

## Scope

- [ ] `crates/flamingoo-core`
- [ ] `crates/flamingood`
- [ ] `crates/flamingoo-cli`
- [ ] `ui/` (plain JavaScript only, no TypeScript)
- [ ] `migrations/` (new forward migration only; never modify applied migrations)
- [ ] Documentation / CI / repository config

## Verification Checklist

- [ ] `cargo check --workspace --all-targets` (when Rust code exists/changes)
- [ ] `cargo test --workspace` (when Rust code exists/changes)
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` (when Rust code exists/changes)
- [ ] `cargo fmt --all -- --check` (when Rust code exists/changes)
- [ ] `cd ui && npm ci && npm run build` (when `ui/` exists/changes)
- [ ] Docs/style hygiene check passes (English-only, zero emojis, zero leftover placeholder markers)

## Security & Invariants Check

- [ ] No plaintext secrets, `.env`, `.key`, or SQLite DB files committed
- [ ] No blocking sync I/O on Tokio worker threads
- [ ] No cross-crate leakage (`axum`/`clap`/`reqwest` absent from `flamingoo-core`)
