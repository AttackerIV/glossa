# glossa

## Agent skills

### Issue tracker

Issues and specs live under `.scratch/<feature-slug>/`. See `docs/agents/issue-tracker.md`.

### Triage labels

Uses the five canonical triage labels (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Before changing platform capture, translation routing, CLI/UX contracts, or distribution, read the relevant ADR in `docs/adr/` (`0001`–`0004`), `GLOSSARY.md`, and `docs/design.md`. Flag any ADR conflict explicitly rather than overriding it silently. See `docs/agents/domain.md`.

## Commits

Enforced locally by `.githooks/commit-msg` (`git config --local core.hooksPath .githooks`, set automatically by `nix develop`) and in `.github/workflows/ci.yml`. Use Conventional Commits with a single `[a-z0-9._/-]` scope (for example, `chore(nix): update prebuilt hashes for v0.1.1`).

## Releases

Follow SemVer 2.0 with `Cargo.toml` as the single manually edited version source (`nix/package-source.nix` reads `Cargo.toml`; `release.yml` rejects tag mismatches).

- `0.x`: Minor (`0.X.0`) for new features, new platforms, or breaking CLI/state/module changes; Patch (`0.x.Y`) for compatible fixes and polish. `1.0.0+`: Major for breaking changes, Minor for compatible features/platforms, Patch for fixes.
- Do not tag standalone releases for docs-only, CI-only, test-only, or pure-refactor commits.
- Release flow: update `Cargo.toml` + `Cargo.lock` → commit `chore(release): prepare vX.Y.Z` → run full local checks → push `main` → push annotated tag `vX.Y.Z`.

## Compass

Start from `docs/design.md`, the relevant `docs/adr/` decision, and active specs in `.scratch/<feature-slug>/`. Check dependencies and acceptance before claiming work.

Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, and `nix flake check` before closing a ticket. For delegated work, check `~/.agents/pstack-models.md` and host availability, then verify the receipt and integrated result.

For continued work use `$navigate` with the agreed scope and stop conditions. After each delivery, recheck the goal against evidence. Resume through the current T3 session.
