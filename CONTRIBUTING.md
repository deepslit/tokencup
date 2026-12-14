# Contributing

1. Read [AGENTS.md](AGENTS.md) (applies to humans too) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
2. Branch from `main`: `feat/<slug>` or `fix/<slug>`. Conventional Commits.
3. Before a PR: `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `pnpm typecheck`.
4. Parser changes need a synthetic fixture under `fixtures/` (never real logs).
5. Changes to `crates/model` must regenerate bindings (`pnpm contract`) and update `docs/API-CONTRACT.md`.
