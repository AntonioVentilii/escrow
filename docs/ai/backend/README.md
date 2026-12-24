# The canister

Read this once per session before touching `src/escrow/` or `scripts/`.

- One Rust crate with `ic-cdk` and `candid`, on the toolchain pinned in `rust-toolchain.toml`.
- Deals, disputes and arbitrators live in stable memory, and an upgrade copies only the small `Config`.
- Tokens move through ICRC-1 and ICRC-2 ledgers. Every deal is an ICRC-7 token, and ICRC-10 lists the
  standards. ICRC-3, the transaction log, is not implemented
  ([why it is planned](../../../src/escrow/README.md#future-expansion)).

## Before every change

- [ ] The code goes in the module that owns the concern: [`structure.md`](structure.md).
- [ ] It follows [`patterns.md`](patterns.md), and reuses what [`reusability.md`](../reusability.md) lists.
- [ ] A status changes only after its validator, through `with_deal`, with `updated_at_ns` and `updated_by`.
- [ ] A flow that changes state has the tests in
      [`testing.md`](../testing.md#what-a-state-changing-flow-needs).
- [ ] After a change to a Candid type or an endpoint, `npm run did` ran and `escrow.did` is committed.
- [ ] The gates in [`pr-and-ci.md`](../pr-and-ci.md#4-local-quality-gates) pass.
- [ ] The page that describes what changed is updated
      ([which one](../governance.md#meta-update-rule)).

A new state, a new role, a new fee model or a new on-chain mechanism goes through an
[RFC](../governance.md#rfc-workflow) first.
