# Repository structure

The canister has its own page, [`backend/structure.md`](backend/structure.md). This one covers
everything around it. A new top-level folder needs the owner first (rule 7).

```
src/escrow/              the canister crate, the only member of the Cargo workspace
├── src/                 the code (backend/structure.md)
├── tests/it/            PocketIC integration tests, one test binary (testing.md)
├── escrow.did           the public interface, generated
└── README.md            the public API, the deal lifecycle, the fees
scripts/                 build, format, lint, test, setup, demo
.github/workflows/       checks, tests, release-please, release
.github/actions/         steps the workflows share: prepare, needs_success, add-and-commit
docs/ai/                 these pages
docs/flows/              one page per deal flow, with diagrams
docs/rfcs/               accepted design decisions
.agents/workflows/       the deploy runbook
.claude/rules/           pointers to docs/ai for Claude Code
TIPS.md                  the tip flow for frontend developers
```

## Where a fact lives

| Fact                                       | Its only home                                                                                     |
| ------------------------------------------ | ------------------------------------------------------------------------------------------------- |
| Dependency versions                        | [`Cargo.toml`](../../Cargo.toml) `[workspace.dependencies]`, [`package.json`](../../package.json) |
| The release version                        | written by release-please in `Cargo.toml`, `package.json` and its manifest                        |
| Tool versions                              | [`dev-tools.json`](../../dev-tools.json)                                                          |
| The stable Rust toolchain                  | [`rust-toolchain.toml`](../../rust-toolchain.toml)                                                |
| Rust and clippy lints                      | `[workspace.lints]` in `Cargo.toml`, [`clippy.toml`](../../clippy.toml)                           |
| Canister ids and networks                  | [`canister_ids.json`](../../canister_ids.json), [`dfx.json`](../../dfx.json)                      |
| The ICRC ledger the tests and the demo use | `LEDGER_RELEASE_TAG` and `LEDGER_WASM_SHA256` in `src/escrow/tests/it/utils/icrc_ledger.rs`       |

## Scripts

- One script per check, `scripts/lint.<what>.sh`, called by `scripts/lint.sh`; the same for
  `scripts/format.<what>.sh`. CI runs `npm run lint` and `npm run format`, so a check added to
  `lint.sh` runs in CI without touching a workflow.
- A new script starts with `#!/usr/bin/env bash` and `set -euo pipefail`, and moves to the repository root
  itself, so it works from any folder. Some older ones, `scripts/setup` among them, still have to be started
  from the root.
- `scripts/setup` reads the install method and the version of a tool from `dev-tools.json`. A tool
  that needs more than that has its own `scripts/setup-<tool>`.
