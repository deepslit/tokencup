# Contributing

1. Read [AGENTS.md](AGENTS.md) (applies to humans too) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
2. Branch from `main`: `feat/<slug>` or `fix/<slug>`. Conventional Commits.
3. Run the [checks for your changes](#checks-for-your-changes) before opening a PR.
4. Parser changes need a synthetic fixture under `fixtures/` (never real logs).
5. Changes to `crates/model` must regenerate bindings (`pnpm contract`) and update `docs/API-CONTRACT.md`.

## Checks for your changes

For changes limited to `docs/`, `site/`, `scripts/release/*.mjs`, the English and Chinese README
and changelog files, or this guide, run these checks with Node.js 22 and Git. They need no
desktop dependencies.

```sh
node --test .github/scripts/ci-scope.test.mjs
node --check site/main.js
npm run test:release
npm run release:check
```

For all other changes, including mixed PRs and workflow edits, also run `cargo fmt --all`,
`cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` and `pnpm typecheck`.

CI checks the PR merge against its base and each push to `main` against the previous tip.
The [scope check](.github/scripts/ci-scope.mjs) considers both sides of renames. If it cannot
read the full diff, CI runs the full suite. Platform smoke tests and signed releases have
their own workflows.
