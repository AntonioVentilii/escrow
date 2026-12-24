# Backend structure and naming

The folder taxonomy is **closed**: do not add new top-level folders
under `src/escrow/src/` without explicit user approval. Place new code
in the folder that already owns the concern.

## Top level (`src/escrow/src/`)

```
src/escrow/src/
├── lib.rs                  Canister entry: init / pre_upgrade / post_upgrade + export_candid!
│
├── api/                    Public endpoints: thin wrappers that delegate to services.
│   ├── mod.rs
│   ├── deals/              Deal lifecycle endpoints (create, fund, accept, …).
│   │   ├── mod.rs
│   │   ├── api.rs          The actual #[ic_cdk::update] / #[ic_cdk::query] functions.
│   │   ├── params.rs       Public Candid argument structs (`CreateDealArgs`, …).
│   │   ├── results.rs      Public Candid view structs and `*Result` enums.
│   │   └── errors.rs       The `EscrowError` enum (the canonical error type).
│   ├── disputes/           Dispute endpoints (open, evidence, vote, finalize, withdraw, queries).
│   ├── arbitrators/        Arbitrator self-service + public queries (registration is in admin/).
│   ├── icrc7/              ICRC-7 NFT query/transfer endpoints + ICRC-10 supported-standards.
│   ├── reliability/        Reliability-score read endpoint.
│   └── admin/              Controller-gated config, arbitrator registry + treasury endpoints, plus the public `get_fees` snapshot.
│
├── services/               Core business logic. A caller, when there is one, is an argument.
│   ├── mod.rs
│   ├── admin.rs            Treasury subaccount wrappers (balance / withdraw / escrow fee collection) for controller-only admin endpoints.
│   ├── arbitrators.rs      Curated arbitrator registry (register, status changes, eligibility).
│   ├── deals.rs            create / accept / reclaim / cancel / consent / reject / sign. Money flows on first action.
│   ├── disputes.rs         Dispute lifecycle: panel draw, evidence, votes, finalize / withdraw payouts, auto-finalize.
│   ├── expiry.rs           Expired-deal dispatcher: tip → refund payer; bound → expiry policy, then tally.
│   ├── housekeeping.rs     Two repeating timers (every 5 minutes): the expiry sweep and the dispute auto-finalize.
│   ├── icrc7.rs            ICRC-7 service logic (token metadata, ownership, transfer rejection).
│   └── reliability.rs      Reliability score (deals as payer or recipient) + open-deal limit checked at create.
│
├── types/                  Internal + public Candid types. Distinguished by visibility.
│   ├── mod.rs
│   ├── arbitrator.rs       Arbitrator profile + status (curated registry).
│   ├── asset.rs            `Asset` enum, the settlement-currency abstraction (today: `Icrc(Principal)` only).
│   ├── deal.rs             Internal `Deal`, `DealStatus`, `Consent`, `DealMetadata`, `DealFees` (incl. `creation_fee`), `Signature`.
│   ├── dispute.rs          `Dispute`, `DisputeConfig`, `DisputePhase`, `DisputeOutcome`, `Vote`, `PanelMember`, `Evidence`.
│   ├── icrc7.rs            ICRC-7 / ICRC-16 `Value`, ownership helpers, metadata builders.
│   ├── ledger_types.rs     ICRC-1 / -2 `Account` + transfer types (re-exported to api).
│   └── state.rs            Canister `Config` + the default allowed ledgers.
│
├── memory.rs               Stable-memory layout (`MemoryId`s), stable maps of deals /
│                           disputes / arbitrators, atomic ID alloc, `Config` save/restore
│                           on upgrade, processing locks.
├── ledger.rs               ICRC-1 / -2 inter-canister call helpers (`send_deal_transfer` records
│                           a deal's in-flight transfer for retries); `raw_rand` wrapper.
├── subaccounts.rs          Deterministic per-deal subaccount derivation.
├── validation.rs           State-machine + consent + input validation.
└── guards.rs               Caller authentication guards (`caller_is_not_anonymous`).
```

## The four-layer rule

```
api/         (public Candid signature)
  ↓
services/    (orchestration, business logic)
  ↓
{validation, ledger, memory, subaccounts}.rs  (single-concern helpers)
```

- **`api/*` functions** are thin: parse args, call `caller()`, hand off
  to a `services::*` function, return the typed `*Result`.
- **`services/*` functions** orchestrate: validate, compute, mutate
  storage via `memory.rs`, schedule ledger calls via `ledger.rs`.
- **Services call each other in one direction only**, the one below. A
  helper two services need goes in `validation.rs`, `ledger.rs`,
  `memory.rs` or `subaccounts.rs`, not in one of the two.

```
housekeeping → expiry, disputes
expiry       → deals, disputes
deals        → disputes, reliability
```

`deals::reclaim` calls back into `expiry` for a bound deal. It is the
only call against the arrows: do not add another.

## Naming conventions

These are **strict**. Rust + clippy + rustfmt enforce most of them; the
rest are on you.

### File suffixes

| Where             | Convention              | Example                                          |
| ----------------- | ----------------------- | ------------------------------------------------ |
| `api/<area>/`     | One module per concern  | `api.rs`, `params.rs`, `results.rs`, `errors.rs` |
| `services/`       | `<area>.rs` per concern | `deals.rs`, `expiry.rs`, `icrc7.rs`              |
| `types/`          | `<area>.rs` per concern | `deal.rs`, `state.rs`, `ledger_types.rs`         |
| Top-level helpers | `<concern>.rs`          | `validation.rs`, `guards.rs`, `memory.rs`        |

### Symbols

| Thing                | Style             | Example                               |
| -------------------- | ----------------- | ------------------------------------- |
| Public function      | `snake_case`      | `validate_can_accept`, `with_deal`    |
| Type / enum / struct | `PascalCase`      | `Deal`, `DealStatus`, `EscrowError`   |
| Enum variant         | `PascalCase`      | `Funded`, `RecipientMismatch`         |
| Module               | `snake_case`      | `deals`, `subaccounts`                |
| Constant             | `SCREAMING_SNAKE` | `MAX_EXPIRED_BATCH`, `SWEEP_INTERVAL` |
| Test function        | a sentence        | `finalize_twice_moves_no_more_funds`  |

### Time variables: `_ns`

Time at the canister boundary is **always** nanoseconds:

- **`_ns`** suffix on every nanosecond field: `created_at_ns`,
  `expires_at_ns`, `funded_at_ns`, `settled_at_ns`, …
- **`_ms`** is reserved for FE-side conversions (in `../pandame/`); the
  canister never sees ms.
- The IC native time source is `ic_cdk::api::time()`, already ns.

### `Option<T>` and `[] | [T]` Candid mapping

Every Rust `Option<T>` becomes a `[] | [T]` in the generated Candid.
On the FE side, `@dfinity/utils`'s `fromNullable` / `toNullable` is the
canonical wrapper: always use those, never `value[0]`.

## Errors

`EscrowError` is the **canonical** error type. Every public endpoint
returns `Result<T, EscrowError>` (or `*Result` enums that inline this
shape for Candid compatibility).

Adding a new variant:

1. Add the variant to `api/deals/errors.rs` with a doc comment
   explaining when it's emitted.
2. Run `npm run did` so `escrow.did` reflects the new variant.
3. Document the trigger condition + which call site emits it.
4. **Do not remove or rename existing variants**: that is a Candid
   breaking change.

See [`patterns.md#errors`](./patterns.md#errors) for the full taxonomy.

## State machine

`DealStatus` transitions are gated by the `validate_can_*` family in
`validation.rs`. The current valid edges (RFC-001 added the `Disputed`,
`ArbitratedSettled`, `ArbitratedRefunded` triple; the two-signature
tally + `Aborted` + a fixed auto-YES expiry rule landed in PR #41
without a preceding RFC, and PR #113 replaced that rule with the
per-deal `expiry_policy`; PR #41 also restructured the create / consent flow into
the **commit-at-first-action** model: `fund_deal` was removed and
money now moves on each party's first interaction with the deal):

```
                      create_deal (creator deposits everything they owe)
                                          │
        ┌─────────────────────────────────┼─────────────────────────────────┐
        ▼ tip (recipient = None)          ▼ bound (3a / 3b)                  │
     Funded                            Created                               │
        │                                 │                                  │
        │                                 ├─ cancel_deal / reject_deal ─▶ Cancelled / Rejected
        │                                 │
        │                                 ▼ consent_deal (counterparty deposits THEIR obligation)
        │                              Funded
        │                                 │
        │ accept_deal(claim_code)         ▼ [two-sig tally]
        ▼                                 ├─ BothYes ──▶ Settled
     Settled                              ├─ BothNo  ──▶ Aborted
                                          ├─ Mixed   ──▶ Disputed (auto-open)
                                          └─ open_dispute ──▶ Disputed
                                                                │
                                                                ├─ majority CC ──▶ ArbitratedSettled
                                                                ├─ majority IC ──▶ ArbitratedRefunded
                                                                ├─ no majority ──▶ Disputed (silent arbitrators replaced, new round, Q9)
                                                                └─ Q12 withdrawn ─▶ ArbitratedSettled / ArbitratedRefunded

EXPIRY (bound deal):     expiry_policy fills in Empty signatures → re-tally → Settled / Aborted / Disputed
EXPIRY (tip):            refund payer → Refunded (also via manual reclaim_deal)
```

`Funded → Settled` / `Aborted` / `Disputed` is driven by the two-party
signature tally in `services::deals::record_signature_and_dispatch`,
called from both `sign_yes` / `sign_no` and (for bound deals) `accept_deal`:

| Tally                | Outcome          | Notes                                                                      |
| -------------------- | ---------------- | -------------------------------------------------------------------------- |
| both `Yes`           | `Settled`        | Recipient receives payout.                                                 |
| both `No`            | `Aborted`        | Same fee math as `Refunded`; refund to payer.                              |
| mixed                | `Disputed`       | Auto-opens via `disputes::open` (or `open_post_expiry` from the sweep).    |
| at least one `Empty` | (stays `Funded`) | Signature recorded; deal sits until the other party signs or expiry fires. |

Direct callers of `open_dispute` follow the legacy explicit path:
caller-as-`No` is recorded on the deal, the panel is selected, status
flips to `Disputed`.

`Settled`, `Refunded`, `Cancelled`, `Rejected`, `Aborted`,
`ArbitratedSettled`, `ArbitratedRefunded` are terminal. `Disputed` is
non-terminal: funds remain in the escrow subaccount until the dispute
resolves.

**Adding a new state or edge requires an [RFC](../governance.md#rfc-workflow).**
The accepted RFC dictates the new transition table; the implementation
PR adds it. (PR #41 was an explicit user-approved exception to ship
without a preceding RFC; future state changes default back to
RFC-first.)

## Where to put new files (decision tree)

1. **Is it a new public endpoint?** → `api/<area>/api.rs` (existing
   area) or, if it doesn't fit any existing area, surface a question
   (rare: almost everything is a deal endpoint).
2. **Is it a new business-logic function?** → `services/<area>.rs`
   (existing area).
3. **Is it a new validator / state-machine check?** → `validation.rs`
   (single file by design).
4. **Is it a new ICRC ledger call helper?** → `ledger.rs` (single
   file by design).
5. **Is it a new caller guard?** → `guards.rs` (single file by
   design).
6. **Is it a new type that crosses the Candid boundary?** → either
   `api/<area>/{params,results,errors}.rs` (public) or
   `types/<area>.rs` (re-exported by api).
7. **Is it a new internal type?** → `types/<area>.rs`.
8. **Is it a new integration test?** → `src/escrow/tests/it/<flow>.rs`,
   declared in `main.rs`. See [`testing.md`](../testing.md).
9. **Is it generated?** → don't create it by hand. Run the generator
   (`npm run did` for `escrow.did`).
10. **None of the above?** → ask. Don't invent a folder.
