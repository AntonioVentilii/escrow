# Backend Patterns

Idiomatic patterns for the Rust escrow canister as it lives in this
repo. If a pattern here disagrees with code in `src/`, the code wins
(truth hierarchy in [`../governance.md`](../governance.md)). Update
this page in the same PR — that's the
[meta-update rule](../governance.md#meta-update-rule).

## The 4-layer call shape

Every public update flow looks like this:

```rust
// 1. api/deals/api.rs — public Candid signature.
#[ic_cdk::update(guard = "caller_is_not_anonymous")]
async fn accept_deal(args: AcceptDealArgs) -> AcceptDealResult {
    services::deals::accept_deal(msg_caller(), args).await.into()
}

// 2. services/deals.rs — business logic, returns Result<T, EscrowError>.
pub async fn accept_deal(
    caller: Principal,
    args: AcceptDealArgs,
) -> Result<DealView, EscrowError> {
    let deal = memory::get_deal(args.deal_id).ok_or(EscrowError::NotFound)?;
    validation::validate_can_accept(&deal, caller, &args.claim_code)?;

    // …mutate via memory::with_deal, then issue the ledger call.
}

// 3. validation.rs — gates the state-machine transition.
pub fn validate_can_accept(
    deal: &Deal,
    caller: Principal,
    claim_code: &Option<String>,
) -> Result<bool, EscrowError> {
    match deal.status {
        DealStatus::Settled => return Ok(true), // idempotent
        DealStatus::Funded => {}
        _ => return Err(EscrowError::InvalidState { … }),
    }
    // …recipient binding + claim-code checks…
}

// 4. ledger.rs — single helper per ICRC call shape.
pub async fn transfer(/* … */) -> Result<u128, EscrowError> { … }
```

**Strict rules:**

- `api/*` functions are thin: parse + guard + delegate + return.
- Services never call `ic_cdk::api::msg_caller()` directly — receive
  the principal from the api wrapper. This is what makes services
  unit-testable.
- Validators are **pure** (no I/O, no `ic_cdk::api::*`). They take
  borrowed input and return `Result<bool, EscrowError>`.
- Storage mutations only via `memory::with_deal`. Never reach
  into the thread-local `STATE` from anywhere else.

## Errors

`EscrowError` (in `api/deals/errors.rs`) is the canonical error type.
All public flows return `Result<T, EscrowError>`, and each endpoint turns
it into a named enum defined with `candid_result!` (`api/mod.rs`).

### Adding a variant

1. Add it to the enum in `api/deals/errors.rs` with a doc comment that
   explains exactly when it's emitted.
2. Map external errors at the boundary — never let `String` from
   `ic_cdk::call::Call` leak past the api layer:

   ```rust
   .await
   .map_err(|e| EscrowError::LedgerError(format!("{e:?}")))?
   ```

3. Run `npm run did` so `escrow.did` reflects the new variant. Commit
   the regenerated `.did` together with the source.

### Don't do this

- ❌ `panic!()` / `unwrap()` / `expect()` in service / api / validation
  code. Use `Result` + `?`.
- ❌ Returning a `String` error type from anything reachable by an
  `ic_cdk::*` annotated function. Always use `EscrowError`.
- ❌ Removing or renaming an existing variant — it's a Candid breaking
  change. Add a new variant and migrate call sites if you need a
  rename.

## Storage — the `with_deal` accessor pattern

`memory.rs` is the single legal owner of the deal map (a
`StableBTreeMap<DealId, Deal>` in stable memory, see
[Stable storage and upgrades](#stable-storage-and-upgrades)). Every
read/write goes through one of these:

| Function                       | Use                                                                                                                           |
| ------------------------------ | ----------------------------------------------------------------------------------------------------------------------------- |
| `insert_new_deal(build)`       | Allocate a new ID and insert. **Only** way to create a deal.                                                                  |
| `get_deal(id) -> Option<Deal>` | Decodes one deal from stable memory.                                                                                          |
| `with_deal(id, f)`             | Reads the deal, runs `f(&mut Deal)`, writes it back in the same borrow. Returns `Option<R>` (None if the deal doesn't exist). |
| `with_deals(f)`                | Read-only access to the whole `DealMap`.                                                                                      |
| `remove_deal(id)`              | Only for `create` undoing its own insert when the ledger refuses the first deposit.                                           |

Disputes (`with_dispute`, `with_disputes`, …) and arbitrators
(`with_arbitrator`, `with_arbitrators`, …) follow the same shape.

Every value a stable map yields is decoded from Candid, so iterating
costs one decode per entry, and the deal map grows with every deal
ever created. Never scan it on a call or a sweep: read an index
instead.

| Index reader                                                    | Gives                                                                 |
| --------------------------------------------------------------- | --------------------------------------------------------------------- |
| `deal_ids_of(p)`                                                | Deals `p` created, pays or receives.                                  |
| `count_active_deals_for(p)`                                     | Open deals `p` created (`DealStatus::is_open`).                       |
| `deal_ids_owned_by(p, from, limit)` / `count_deals_owned_by(p)` | Deals whose ICRC-7 token `p` owns.                                    |
| `reliability_counts(p)`                                         | `p`'s concluded deals, as `Deal::reliability_vote` counts them.       |
| `dispute_ids_of(p)`                                             | Disputes `p` sits on the panel of, or whose deal it pays or receives. |
| `next_expired_batch` / `next_dispute_batch`                     | The sweeps' due deals and open disputes.                              |

`insert_new_deal`, `with_deal`, `remove_deal`, `insert_new_dispute`
and `with_dispute` update every index after the write, so a service
never touches them. A new query that would scan gets its own index in
`memory.rs`, updated in `reindex_deal` / `reindex_dispute`. When an
index changes what it holds, bump `INDEX_VERSION`: the next upgrade
rebuilds every index once from the deals and disputes.

The rebuild runs inside `post_upgrade`, so it is the one place where a
full scan still happens: one decode per deal and per dispute, plus the
index writes. It must fit in the upgrade's instruction limit. If it
does not, `post_upgrade` traps and the IC rolls the whole upgrade back,
stable memory included: the previous wasm keeps running unchanged,
and the bump needs a rebuild spread over several messages
instead. Bump `INDEX_VERSION` only while that cost is known to fit.

In `with_deals` / `with_disputes` / `with_arbitrators`, use `keys()` /
`keys_range()` when only the IDs are needed, and remember that
`values()` and `range()` yield owned values (`range()` yields entries:
`entry.key()`, `entry.value()`).

**Always update `updated_at_ns` and `updated_by` when mutating a
deal**, otherwise the audit metadata drifts. Idiom:

```rust
memory::with_deal(deal_id, |deal| {
    deal.status = DealStatus::Settled;
    deal.settled_at_ns = Some(now_ns);
    deal.updated_at_ns = Some(now_ns);
    deal.updated_by = Some(caller);
})
.ok_or(EscrowError::NotFound)?;
```

### Stable storage and upgrades

Deals, disputes, arbitrators, the two ID counters and the indexes
live in `ic-stable-structures` maps and cells, each in its own
virtual memory of one `MemoryManager`. The `MemoryId` constants at the top of
`memory.rs` are the layout: a new structure takes the next free id,
and an id is never reused or renumbered. `Config` is small and
bounded, so it stays on the heap (`memory::CONFIG`) and `pre_upgrade`
writes it to its own virtual memory. An upgrade therefore costs the
same whatever the number of deals. `post_upgrade` must still re-arm
the housekeeping timers. Per-deal locks and sweep cursors are
transient heap state and are not persisted.

Stored values are Candid, decoded entry by entry when read. When you
change a stored type (`Deal`, `Dispute`, `ArbitratorProfile`,
`Config`, or any type nested in them):

- **A new field is `Option<T>`.** Entries written before it decode it
  as `None`. A new required field cannot be decoded from those
  entries: `restore_state` decodes the oldest entry of each map, so
  such an upgrade traps and is rolled back rather than breaking every
  later read.
- **A new enum variant is fine.** Renaming or removing a variant, or
  renaming a field, breaks the entries that hold it.
- **A required field or a breaking rename needs a reinstall**, which
  wipes every deal. While the canister is pre-1.0 and the staging
  instance holds nothing worth keeping, that is acceptable when asked
  for; otherwise use `Option<T>`.

## Idempotency — a hard contract

All funding / settlement / refund flows must be replay-safe. The expiry
sweep (`services::housekeeping`) relies on this: it scans every 5
minutes, and if a deal happens to be reclaimed by the payer between
two sweeps, the next sweep must no-op rather than double-refund.

The pattern is **early-return-Ok on already-terminal status**:

```rust
match deal.status {
    DealStatus::Refunded => return Ok(true), // idempotent
    DealStatus::Funded => {}
    _ => return Err(EscrowError::InvalidState { … }),
}
```

The validator returns `Ok(true)` to mean "the operation is already
done; no further work needed". The service then short-circuits.

When you write a new state-changing flow, add an integration test
that calls it **twice** and asserts the second call is a no-op (same
status, same `_at_ns` fields).

### Payouts made of several transfers

Ledger transfers are not atomic with each other. A payout that needs
more than one transfer records each one on the record as soon as it
lands, and a retry skips what is already recorded:

- Deal settlement and refund (`execute_accept` / `execute_refund`)
  store the first transfer in `Deal.pending_payout` before the second
  one runs. While it is set the deal can only finish that payout:
  `finish_pending_payout` runs first in `accept_deal`, `reclaim_deal`
  and the expiry sweep, and `validate_no_pending_payout` refuses
  signing and opening a dispute.
- A cancel or reject of a `Created` deal (`execute_terminate`) returns
  the payer's deposit, then the recipient's, and stores the payer's
  return in `Deal.pending_payout` the same way, with `Cancelled` or
  `Rejected` as the target. Only a retry of the same call finishes it
  (`recorded_first_transfer` refuses the other one), and
  `finish_pending_payout` leaves it alone: it only finishes the
  payouts of `Funded` deals.
- Dispute payouts mark each panel member with `paid_at_ns` and the
  `payout_ledger_fee` the transfer cost. A later transfer that
  depends on the earlier ones (the prevailing payout) deducts the
  recorded fees, never the current fee times the number of
  transfers: the ledger fee can change between two attempts. The
  panel transfers go through `ledger::send_deal_payout`, which keeps
  the fee read for the first attempt on the pending transfer and
  returns it when a resend is answered `Duplicate`, so the fee
  recorded on the seat is the one the landed transfer paid. The
  prevailing payout (`PayoutSize::AtMostBalance`) never asks for more
  than the subaccount holds less one ledger fee, so a wrong record
  cannot leave the dispute unable to close.

A tip has no recipient until it is paid: `execute_accept` binds the
claimer in the write that stores the landed payout, never before, so a
failed payout leaves an unclaimed tip that the tip path can claim
again. While the payout is unanswered its `SettlementPayout` record in
`Deal.pending_transfer` is the claim in flight
(`validation::pending_tip_claimer`): `validate_can_accept` refuses any
other claimer, and `finish_pending_payout` resends the payout to the
claimer rather than letting `reclaim_deal` or the expiry sweep refund
the tip.

These records cover a transfer whose reply came back. One whose
outcome is unknown (the canister trapped after the call, a reject that
may have left the ledger changed, an unreadable reply) is covered by
`Deal.pending_transfer` and the ledger's deduplication instead (see
[ICRC ledger calls](#icrc-ledger-calls)). Test it with the ledger on a
subnet that runs before the escrow's in each round (the NNS subnet, as
in `tests/it/ledger_dedup.rs` and
`Env::with_ledger_on_the_nns_subnet` in
`tests/it/disputes_money_flow.rs`), with the helpers of
`tests/it/utils/unanswered.rs`: `leave_unanswered` stops the ledger
once the record appears, so the transfer meets a stopped ledger, then
`land_as_escrow` sends the recorded transaction to the ledger as the
escrow canister before the escrow's own retry.

Test the stop between two transfers with the ledger on a second
subnet (`IcrcLedgerBuilder::on_subnet`): on one subnet both transfers
finish in the same round and the ledger cannot be stopped in between.

## Settlement asset abstraction (`types/asset.rs`)

Every deal records its settlement currency as an `Asset` enum, **not**
a bare `Principal`. Today the enum carries a single variant —
`Asset::Icrc(Principal)` — but the shape is what makes future
settlement domains (EVM ERC-20, native EVM, Solana SPL, …) a Candid
**variant addition** instead of a breaking field rename on every
public type.

The contract:

- **Public Candid surface** (`Deal`, `CreateDealArgs`, `DealView`, `ClaimableDealView`) carries
  `asset: Asset`. Never reintroduce a `token_ledger: Principal` field at this layer.
- **Service code** that needs the underlying ICRC ledger principal goes through
  `asset.as_icrc()?`. This returns `Result<Principal, EscrowError::UnsupportedAsset>` — today
  always `Ok` (only one variant exists) but the explicit `?` is what makes adding a new variant
  later land as a typed rejection at every existing call site instead of a silent
  mis-dispatch.
- **Accepted ledgers and their fees.** The canister stores only the canister ids of the ledgers it
  accepts (`Config.allowed_ledgers`; defaults in `types::state::DEFAULT_LEDGERS`, written as text ids).
  Symbol, decimals and fee belong to the ledger and can change, so they are read from it, never stored.
  `create_deal` checks the id (`validation::validate_allowed_ledger`) before the first call to the
  ledger, then computes the escrow and creation fees as `Config.*_fee_multiplier` times the live
  `icrc1_fee` and snapshots them on the deal. The controller adds or removes a ledger with
  `admin_add_allowed_ledger` / `admin_remove_allowed_ledger`; `list_allowed_ledgers()` is public.
  `DisputeConfig.arbitration_min_fee` is still one value in base units for every ledger (default
  `0`). Integration tests that install their own ledger add it with `IcrcLedger::allow_in`.
- **`ledger.rs`** is still ICRC-only. When a non-ICRC variant lands, add a new helper module per
  domain (e.g. `evm.rs`) and dispatch from the service via a `match deal.asset { Asset::Icrc(_)
=> ledger::transfer(...).await?, Asset::Erc20(_) => evm::transfer(...).await?, … }`.
- **ICRC-7 metadata** exposes both the new structured keys (`escrow:asset_kind`, `escrow:asset`)
  and, for ICRC deals only, the legacy `escrow:token_ledger` key, so off-chain indexers built
  against the pre-asset interface keep working.
- **ICRC-7 metadata is public** (any caller, anonymous included), so `types::icrc7::deal_to_metadata`
  holds only what a wallet needs to show the token: `icrc7:name`, `escrow:status`, the asset keys
  and `escrow:token_symbol`. Never add parties, amount, title, note or any other deal detail there;
  those go through the authenticated deal queries (`get_deal`, `list_my_deals`). The full list of
  what is public is in `src/escrow/README.md#what-is-public`.

**Don't** pattern-match `Asset::Icrc(...)` directly outside the
asset-dispatch layer (`as_icrc()` / `kind()`). When a second variant
lands you want compiler errors at every dispatch site, not silent
fallthroughs. The one place we currently DO pattern-match (the
`escrow:token_ledger` legacy metadata key) carries an `#[expect(
irrefutable_let_patterns)]` so the lint will fire as soon as a second
variant exists, forcing a deliberate revisit.

## ICRC ledger calls

`ledger.rs` is the single owner of `ic_cdk::call::Call`. The pattern:

```rust
pub async fn transfer_from(
    ledger: Principal,
    from: Account,
    to: Account,
    amount: u128,
    key: TransferKey,
) -> Result<u128, EscrowError> {
    let args = TransferFromArgs {
        memo: Some(key.memo),
        created_at_time: Some(key.created_at_time),
        /* … */
    };

    let response = Call::unbounded_wait(ledger, "icrc2_transfer_from")
        .with_args(&(args,))
        .await
        .map_err(|e| EscrowError::LedgerError(format!("{e:?}")))?;

    let (inner_result,): (Result<Nat, TransferFromError>,) = response
        .candid_tuple()
        .map_err(|e| EscrowError::LedgerError(format!("{e:?}")))?;

    // `Ok` and `Duplicate { duplicate_of }` are both the block index.
    transfer_from_block_index(inner_result)
}
```

**Strict rules:**

- Two-step error mapping: `LedgerError` for transport / decoding
  failures, `TransferFailed` for ledger-accepted-but-failed responses.
- Every outgoing transfer carries a `TransferKey`: a `created_at_time`
  and a memo (the `TransferLeg` code, then the deal id big-endian),
  and leaves the fee to the ledger (`fee: None`). The ledger
  deduplicates a transaction sent again with exactly the same
  arguments inside its transaction window and answers `Duplicate`,
  which the helpers return as the block index of the first attempt.
  An explicit fee would defeat that: the ledger checks it before it
  looks for a duplicate, so after a fee change a resend gets `BadFee`
  even when the first attempt landed.
- A deal's retryable legs (deposits at `consent_deal`, payouts,
  refunds, returns, dispute payouts) go through
  `ledger::send_deal_transfer(deal_id, leg, from, to, amount)`, under
  the deal's lock, storing the returned block in the same message. It
  records the leg on `Deal.pending_transfer` before sending: accounts,
  amount, the `created_at_time` taken at that first attempt (per leg,
  not per deal) and the subaccount balance read just before. A retry
  of the same leg resends that record exactly, whatever amount the
  flow computes now. A flow that accounts for the fee each transfer
  paid (the panel payouts) uses `ledger::send_deal_payout` instead,
  which reads the ledger fee just before each attempt, records the
  one of the first attempt, and returns with the block the fee the
  landed transaction paid (the recorded one on `Duplicate`, the one
  just read when the attempt itself landed), and can cap the first attempt at the
  subaccount balance less one fee (`PayoutSize::AtMostBalance`). The record is dropped when the leg landed, or
  when a reply proves it did not (a refusal on the first attempt, or
  `InsufficientFunds` / `InsufficientAllowance`, which the ledger
  gives only after its duplicate check).
- The transaction window is the ledger's own: nothing assumes 24
  hours. When a resend gets `TooOld`, or a different leg finds a record
  left behind, the deal subaccount balance against the recorded one
  decides (`ledger::recorded_transfer_landed`): not landed, the record
  is dropped and the leg sent anew with a fresh time; landed, nothing
  is sent and the record stays for a check by hand. The escrow fee
  collection skips a deal with a record, so only the recorded leg can
  have lowered the canister's own balance of that deal in between.
- A new leg gets its own `TransferLeg` variant with the next free
  code. The same economic leg sent by two flows (a refund by the
  expiry sweep or by `reclaim_deal`) shares one variant, so either
  flow resends the other's record. Never renumber a code.
- One-shot transfers keep a fresh `TransferKey::for_deal(id, leg,
time())` and no record: the deposits of `create_deal` (never retried
  as such), and the escrow fee collection, whose record is the
  subaccount balance (a reused time would make the ledger mistake a
  later collection of the same amount for a retry). A
  controller-triggered transfer with no deal (treasury withdrawal)
  takes the time from its caller, so the caller can retry it.
- `Nat` always decoded via `nat_to_u128` (not direct `as u128`).
- Sending what a subaccount holds (escrow fee collection, the recorded deposit of a deal
  `create_deal` cancelled) reads its balance and sends `ledger::amount_after_fee(..)` of it:
  the transfer leaves nothing of that amount behind, so a retry moves nothing.
- New ICRC method? Add a new helper in `ledger.rs`. Don't inline `Call`
  construction in a service.
- Token metadata (symbol, name, decimals, fee) belongs to the ledger and can
  change. `create_deal` reads it once with `ledger::token_metadata`
  (`icrc1_metadata`) and snapshots it on the deal (`Deal.token`,
  `DealFees.ledger_fee_at_create`); nothing else stores it.

## Caller guards

`guards.rs` provides:

- `caller_is_not_anonymous` — applied to **every** public update
  endpoint via `#[ic_cdk::update(guard = "…")]`. Public read queries
  may also use it; ICRC-7 NFT queries don't (they're public).
- `caller_is_controller` — admin endpoints.

Authorisation **beyond** non-anonymous (e.g. payer-only, recipient-
only, payer-or-recipient) is **not** a guard — it's a check inside the
relevant `validate_can_*` function in `validation.rs`. Reason: those
checks need access to the deal record, which the guard signature
doesn't allow.

## List endpoints

A list endpoint takes an optional `offset` and `limit` and cuts its result with `api::Page`, which holds
the default and the maximum. An offset past the end gives an empty page, however large it is.

## Subaccounts

Each deal gets a deterministic 32-byte subaccount derived from its
`DealId` — see `subaccounts.rs`. Always use the helper; don't
hand-roll a derivation.

```rust
let subaccount = subaccounts::derive_for_deal(deal_id);
```

The escrow's funded subaccount is `Account { owner: <canister id>,
subaccount: Some(subaccount) }`. The canister can `transfer` from this
subaccount on settlement / refund (using `from_subaccount`).

## Random data (`raw_rand`)

The IC management canister's `raw_rand` is used to generate the 128-bit
claim code at deal creation. The wrapper is `ledger::raw_rand` (yes,
it lives in `ledger.rs` because it's an inter-canister `Call`).

```rust
let (random_bytes,) = ledger::raw_rand().await?;
let claim_code = hex::encode(&random_bytes[0..16]);
```

Never call `Call::unbounded_wait(Principal::management_canister(), …)`
inline — go through the helper.

## State machine

Every `DealStatus` transition goes through a `validate_can_*` function.
The current map (in `validation.rs`):

| Function                    | From                              | To                                                                                                                             |
| --------------------------- | --------------------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| `validate_can_accept`       | `Funded` (tip) / `Funded` (bound) | tip → `Settled`; bound → routes through sign-tally (records recipient `Yes`)                                                   |
| `validate_can_reclaim`      | `Funded` + expired                | tip → `Refunded`; bound → routes through expiry auto-tally dispatcher                                                          |
| `validate_can_cancel`       | `Created` / `Cancelled`           | `Cancelled` (refunds creator's create-time deposit minus 1 LF); see below for `Cancelled`                                      |
| `validate_can_consent`      | `Created` / `Funded`              | `Created` → `Funded` (counterparty deposits THEIR obligation; auto-flip when both consents `Accepted`); `Funded` is idempotent |
| `validate_can_reject`       | `Created`                         | `Rejected` (refunds creator's create-time deposit minus 1 LF)                                                                  |
| `validate_can_sign`         | `Funded` + bound + within expiry  | (records signature; tally then dispatches to `Settled` / `Aborted` / `Disputed` — see below)                                   |
| `validate_can_open_dispute` | `Funded` + bound                  | `Disputed` (returns `Ok(true)` if already `Disputed`) — RFC-001 + PR #41                                                       |

`validate_can_cancel` returns `Ok(true)` on a `Cancelled` deal, and
`cancel_deal` then runs `return_cancelled_deposit`: when `create_deal`
cancelled the deal itself (creation fee failed, or the deposit's
outcome was uncertain) it recorded the creator's deposit in
`Deal.unreturned_create_deposit`, and the retry sends the creator at
most that much, then clears it. Money is only ever sent to a party the
deal records it for: anything else left in a subaccount (such as money
sent to it directly) stays there. A counterparty deposit whose
`consent_deal` reply was lost is recorded (`Deal.pending_transfer`):
before returning the deposits, a cancel or reject judges it from the
subaccount balance (`ledger::recorded_transfer_landed`) and, if it
landed, counts the depositor's consent as `Accepted`, so it is returned
with the rest.

`validate_can_fund` was removed in PR #41 alongside the `fund_deal`
endpoint — funding now happens inside `create_deal` (creator's
deposit) and `consent_deal` (counterparty's deposit) under the
**commit-at-first-action** model.

`validate_can_open_dispute` takes an `allow_expired: bool` flag — `false` for direct callers
(`open_dispute`), `true` for the system-only `disputes::open_post_expiry` path used by the
expiry sweep when the tally after the deal's expiry policy produces a `Mixed` outcome on an already-expired deal.

The two-signature tally (driven by `validation::tally_signatures`) maps
`(payer_signature, recipient_signature)` to a dispatch:

| Tally                | Dispatch                                   | Resulting `DealStatus`                                     |
| -------------------- | ------------------------------------------ | ---------------------------------------------------------- |
| both `Yes`           | `services::deals::execute_accept`          | `Settled`                                                  |
| both `No`            | `services::deals::execute_refund(Aborted)` | `Aborted` (new terminal; same fee math as `Refunded`)      |
| mixed `Yes` / `No`   | `services::disputes::open`                 | `Disputed` (auto-opened; the latest signer is the opener)  |
| at least one `Empty` | (no dispatch; deal stays `Funded`)         | `Funded` (signature recorded for next call / expiry sweep) |

At expiry the housekeeping sweep (`services::expiry::process_expired`)
applies `validation::apply_expiry_policy` first: a signature a party
gave stands, and an `Empty` one is filled in as the deal's
`expiry_policy` says (`ReleaseToRecipient`, the default: `Yes`;
`RefundToPayer`: `No`; `OpenDispute`: the opposite of the other
signature, so any silence opens a dispute). Then it runs the same tally +
dispatch table; the dispute's opener of record is the party whose
effective signature is `No`. Tip flows
(`recipient = None`) bypass the tally entirely and fall back to the
legacy "refund payer on expiry" behaviour since signatures don't apply
without a bound counterparty.

The dispute-side state then advances inside `services/disputes.rs`
without further `validate_can_*` entries (phase / deadline gates live
in the service itself):

| Service function         | Dispute phase before   | Dispute phase after  | Deal status after          |
| ------------------------ | ---------------------- | -------------------- | -------------------------- |
| `submit_evidence`        | `Evidence`             | `Evidence`           | `Disputed` (unchanged)     |
| `cast_vote`              | `Evidence` / `Voting`  | `Voting`             | `Disputed` (unchanged)     |
| `finalize` (majority CC) | `Voting` past deadline | `Resolved`           | `ArbitratedSettled`        |
| `finalize` (majority IC) | `Voting` past deadline | `Resolved`           | `ArbitratedRefunded`       |
| `finalize` (no majority) | `Voting` past deadline | `Voting` (new round) | `Disputed` (unchanged, Q9) |
| `withdraw` (matching CC) | `Evidence`             | `Resolved`           | `ArbitratedSettled` (Q12)  |
| `withdraw` (matching IC) | `Evidence`             | `Resolved`           | `ArbitratedRefunded` (Q12) |

`submit_evidence` also caps each principal at `validation::MAX_EVIDENCE_PER_SUBMITTER`
pieces per dispute (`validate_evidence_count`, `TooMuchEvidence`), so the dispute
record stays well under the reply size limit and one party cannot use up the other's room.

Every `DisputeView` is built for the caller it goes to, with `DisputeView::for_viewer(&dispute, caller)`;
there is no `From<&Dispute>`. Until `Dispute::results_disclosed()` (phase `Resolved`) it keeps only the
caller's own vote, so services that end a flow (`finalize_inner`, `start_new_round`,
`withdraw_finalize_locked`) return the `Dispute` and the public service function builds the view.
`PublicDisputeView` gates its tally and outcome on the same `results_disclosed()`.

**Adding a new transition** requires an [RFC](../governance.md#rfc-workflow).
The accepted RFC dictates the transition table; the implementation PR
adds it.

## Integration tests

Live under `src/escrow/tests/`. Driven by `pocket-ic`. Required to be
green on every PR.

The shape:

```rust
#[tokio::test]
async fn test_accept_funded_deal_settles() {
    let pic = setup_pic().await;
    let escrow = install_escrow(&pic).await;
    let ledger = install_test_ledger(&pic).await;

    let payer = test_principal("payer");
    let recipient = test_principal("recipient");

    // … create + fund + accept …

    let deal = call_get_deal(&pic, escrow, payer, deal_id).await;
    assert_eq!(deal.status, DealStatus::Settled);
}
```

**For every state-changing flow you add, write at least:**

1. The happy-path test.
2. The idempotency test (call twice, assert no-op).
3. The negative tests (wrong caller, wrong state, expired, etc.) for
   each `EscrowError` variant the flow can emit.

Helpers (`setup_pic`, `install_escrow`, etc.) live in the test crate —
extend them rather than duplicating setup boilerplate.

## Anti-patterns (do not do these)

- `unwrap()` / `expect()` outside test code.
- `panic!` for unreachable cases — model them in `EscrowError`
  (`InvalidState { expected, actual }` is the catch-all).
- Mutating `Deal.status` outside a `validate_can_*` check.
- Reaching into `STATE` directly from a service / api function.
- Service-to-service calls — extract shared logic into `validation.rs`
  or `ledger.rs` instead.
- Inline `Call::unbounded_wait` in a service — go through `ledger.rs`.
- Hand-editing `escrow.did` — regenerate via `npm run did`.
- Issue or PR numbers in the doc comments of Candid types and
  endpoints: `npm run did` copies them into `escrow.did`, which
  PandaMe imports as generated code. Say what the field means; the
  history belongs in the commit.
- Removing or renaming a Candid variant / field / method without a
  user prompt asking for the breaking change.
- Adding a new `EscrowError` variant without a corresponding
  `npm run did` regen + a doc comment + a test that triggers it.
- Catching an error and silently swallowing it — propagate via `?` or
  map to a typed variant.
- A timer / `set_timer_interval` that doesn't have a re-entrancy
  guard. The existing one in `services/housekeeping.rs` uses a
  thread-local `SWEEP_RUNNING: Cell<bool>` flag plus an RAII
  `SweepGuard` that resets the flag on drop — follow that pattern.
  (Note: the per-deal lock `PROCESSING: BTreeSet<DealId>` in
  `memory.rs` is a different mechanism — it serialises concurrent
  async flows on the **same deal** via `memory::lock_deal`, used by
  the deal services, not by the sweep. Hold the returned `DealLock`
  guard (`let _lock = lock_deal(id)?;`) for as long as the lock is
  needed: it releases on drop, so a trap after an `await` cannot leave
  the deal locked. Never pair a manual acquire with a manual release.)
- A sweep that always takes the first N due items. A batch that keeps
  failing would then come back first forever and starve the rest. Take
  batches with `memory::next_expired_batch` / `memory::next_dispute_batch`
  (or `memory::next_fee_batch` for the escrow fee collection), which
  start after the last item of the previous batch and wrap around. Each
  sweep keeps its own cursor so one does not make another skip items.
