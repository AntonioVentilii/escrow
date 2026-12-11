# Backend AI Guide

If you are about to touch anything under `src/escrow/src/`,
`src/escrow/tests/`, or `scripts/**`, this is your starting point.
Read it once per session.

> Higher up the chain: [`AGENTS.md`](../../../AGENTS.md) → [`docs/ai/`](../README.md).

## Pre-flight checklist (every change)

- [ ] I read [`AGENTS.md`](../../../AGENTS.md) and the
      [core rules](../../../AGENTS.md#2-core-rules-read-before-every-change).
- [ ] I know which folder my code belongs in — see
      [`structure.md`](./structure.md).
- [ ] My code follows [`patterns.md`](./patterns.md): `Result<T, EscrowError>` returns,
      `caller_is_not_anonymous` guards on every public endpoint, state mutations only via a
      `validate_can_*` function + a `with_deal` accessor, idempotent flows.
- [ ] If I added a new public endpoint or changed a Candid-bearing
      type, I ran `npm run did` and committed the regenerated
      `escrow.did`.
- [ ] If I added a new `EscrowError` variant, I documented it in the
      Rust enum **and** noted the call site that produces it.
- [ ] I added or updated a `pocket-ic` integration test for any new
      lifecycle path. Idempotency tests (call the function twice, expect
      the second call to be a no-op) for any state-changing flow.
- [ ] Local quality gates pass —
      [`../pr-and-ci.md`](../pr-and-ci.md#4-local-quality-gates).
- [ ] PR title + body match conventions — [`../pr-and-ci.md`](../pr-and-ci.md).
- [ ] If I introduced a new pattern, I updated `docs/ai/**` in the
      same PR ([meta-update rule](../governance.md#meta-update-rule)).
- [ ] If I implemented part of an accepted RFC, I referenced its
      number in the commit body.

## Stack at a glance

- **Rust + `ic-cdk` + `candid`.** Single canister, single workspace.
  Toolchain pinned via `rust-toolchain.toml`.
- **Storage:** deals, disputes and arbitrators in `ic-stable-structures`
  `StableBTreeMap`s, so upgrades copy nothing but the small `Config`
  (see [`patterns.md`](./patterns.md#stable-storage-and-upgrades)). The
  `memory.rs` accessor API (`with_deal`, `with_deals`) is the single
  legal way to touch storage.
- **Standards compliance:** ICRC-1 / ICRC-2 (token transfers via the
  ledger), ICRC-7 (every deal is an NFT), ICRC-10 (supported-standards
  discovery). See [`src/escrow/README.md`](../../../src/escrow/README.md).
- **Tests:** unit tests inline in modules; integration tests under
  `src/escrow/tests/` driven by `pocket-ic`. The integration suite is
  required to be green on every PR.
- **Frontend:** [`../pandame/`](https://github.com/RetroPandaClub/pandame) consumes the
  Candid interface. Coordinate breaking changes — see
  [`../pr-and-ci.md#9-cross-repo-coordination-pandame`](../pr-and-ci.md#9-cross-repo-coordination-pandame).

## Where things go

The folder taxonomy, one line per module, lives in
[`structure.md`](./structure.md): read it before adding or moving a file.
`src/escrow/escrow.did` is generated (`npm run did`, never hand-edit) and
`src/escrow/tests/` holds the pocket-ic integration suite.

## What "good" looks like in this repo

A 10x change is small, focused, and reuses what's there. Recent merged
PRs to learn from (from `git log` on `main`):

- `chore: bump version to 0.0.3` — single-purpose release commit.
- `fix(clippy): restore allow_attributes = deny (main still has allow)` (#24)
  — single lint nit, contained scope, mentions the upstream context.
- `ci(release): add Release workflow` (#23) — single piece of
  infrastructure, doesn't touch any code.

If your PR doesn't look like one of those (single verb, single
concern, small diff), reconsider scope before continuing. Substantive
design changes (new states, new endpoints, new mechanisms) go through
an [RFC](../governance.md#rfc-workflow) first.
