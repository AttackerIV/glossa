# glossa

## Agent skills

### Issue tracker

Issues and specs are tracked as local markdown files under `.scratch/<feature-slug>/`. See `docs/agents/issue-tracker.md`.

### Triage labels

Uses the five default canonical triage labels (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context layout (`GLOSSARY.md` and `docs/adr/` at the repo root, created lazily when needed). See `docs/agents/domain.md`.

## Commits

Use Conventional Commits: `<type>(<optional-scope>): <imperative English subject>`.
Allowed types: `feat`, `fix`, `docs`, `chore`, `build`, `ci`, `refactor`, `test` (for example, `chore(nix): update prebuilt hashes for v0.1.1`).

## Releases

Follow SemVer 2.0 with `Cargo.toml` as the single manually edited version source (`nix/package-source.nix` reads `Cargo.toml`; `release.yml` rejects tag mismatches).

- `0.x`: Minor (`0.X.0`) for new features, new platforms, or breaking CLI/state/module changes; Patch (`0.x.Y`) for compatible fixes and polish. `1.0.0+`: Major for breaking changes, Minor for compatible features/platforms, Patch for fixes.
- Do not tag standalone releases for docs-only, CI-only, test-only, or pure-refactor commits.
- Release flow: update `Cargo.toml` + `Cargo.lock` → commit `chore(release): prepare vX.Y.Z` → run full local checks → push `main` → push annotated tag `vX.Y.Z`.

## Compass

Start from the design spec in `docs/design.md` and original tickets in `docs/agents/issue-tracker.md`. Check dependencies and acceptance before claiming work. Record evidence and unresolved decisions there.

Run `cargo test`, `cargo fmt --check`, `cargo clippy -- -D warnings`, and `nix flake check` (once the flake is in place) before closing a ticket. For delegated work, check `~/.agents/pstack-models.md` and host availability, then verify the receipt and integrated result.

For continued work use `$navigate` with the agreed scope and stop conditions. After each delivery, recheck the goal against evidence. Resume through the current T3 session.
