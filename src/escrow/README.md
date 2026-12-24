# Escrow Engine Canister

An Internet Computer escrow canister implementing **tip and deal flows** under a single principle, **commit-at-first-action**: every party deposits everything they owe as part of their first money-moving call (creator → `create_deal`, counterparty → `consent_deal`); there is no separate `fund_deal` step. For **two-party deals** both sides record a settlement signature (`Yes` / `No`) after both have deposited and the tally drives the outcome. For **tips** (unknown recipient) a claim code lets anyone claim before expiry, and otherwise the payer is refunded. Bound deals also pay a small `creation_fee` at create time that lands in the canister's treasury subaccount as an anti-spam deterrent: drainable only by canister controllers. Each deal is also exposed as an **ICRC-7 non-fungible token**, making deals queryable via standard NFT interfaces.

## Security model

### Claim codes

Every deal is assigned a **cryptographically random 128-bit claim code** (32-character hex string) generated via the IC management canister's `raw_rand`. This code is the bearer secret that authorizes fund release for open (unbound-recipient) deals.

- The QR code / share link encodes `deal_id + claim_code`, not just `deal_id`.
- `deal_id` remains a sequential `u64` used for ICRC-7 token IDs and subaccount derivation: knowing the ID alone is not sufficient to claim funds.
- Recipient-bound deals do not require the claim code (the caller's principal is the auth).
- The claim code is returned to the creator in `DealView` but is **never** exposed via `get_claimable_deal`.

### Consent and settlement signatures

Two distinct mechanisms gate funds across the lifecycle:

**Pre-funding consent** (`Consent` enum: `Pending` / `Accepted` / `Rejected`): gates whether the deal can be funded at all:

- The creator's consent is automatically set to `Accepted` at creation time.
- For deals with a known counterparty, the counterparty must call `consent_deal` before funding can proceed.
- A first `consent_deal` after `expires_at_ns` is rejected with `Expired` and pulls nothing; the creator can still cancel the deal and recover the deposit.
- For tips (unknown recipient), the recipient's consent is implicitly granted when they claim.
- Either party can call `reject_deal` to permanently refuse, transitioning the deal to `Rejected`.

**Post-funding settlement signatures** (`Signature` enum: `Empty` / `Yes` / `No`, bound deals only): drive the terminal outcome of a `Funded` deal via a two-party tally:

- Each bound party calls `sign_yes` or `sign_no` (latest-wins while `Funded`).
- The tally fires on each call: both `Yes` → `Settled`; both `No` → `Aborted`; mixed → auto-`Disputed`; one still `Empty` → deal stays `Funded`.
- At expiry the deal's `expiry_policy` fills in any `Empty` signature (default `ReleaseToRecipient`: `Yes`; `RefundToPayer`: `No`; `OpenDispute`: any silence opens a dispute; explicit votes always preserved), then the same tally runs.
- `accept_deal` for bound deals routes through `sign_yes` for the recipient: calling it records the recipient's `Yes` and only settles when the payer also signs `Yes`, or at expiry if the deal's `expiry_policy` counts the payer's silence as `Yes` (the default, `ReleaseToRecipient`).
- Tips have no signatures: they're claimed unilaterally with `accept_deal` + `claim_code`.

### What is public

The ICRC-7 queries take any caller, the anonymous principal included. They expose:

- `icrc7_token_metadata`: only what a wallet needs to show the token. The keys are `icrc7:name` (`"Escrow Deal #<id>"`), `escrow:status`, `escrow:asset_kind`, `escrow:asset`, `escrow:token_symbol` and, for ICRC deals, `escrow:token_ledger`. Nothing else.
- `icrc7_tokens`, `icrc7_total_supply`: every deal id.
- `icrc7_owner_of`, `icrc7_tokens_of`, `icrc7_balance_of`: the token owner, which is a party of the deal (the payer, or the recipient once the deal is `Settled` / `ArbitratedSettled`). ICRC-7 needs an owner per token, so this stays public.

Parties, amount, title, note, claim code, fees, signatures, consents and timestamps are not in the ICRC-7 metadata. The full deal is served by `get_deal` and `list_my_deals`, which answer only the deal's creator, payer and recipient (and `get_deal` also the arbitrators on the panel of its dispute).

`get_claimable_deal` (amount, asset, token, status, expiry, title and note, for the share-link preview) answers the deal's creator and parties, and anyone else only with the deal's claim code, which the share link carries. No payer, recipient or claim code in it.

Other queries that any signed-in (non-anonymous) principal may call:

- `get_public_dispute`: phase, deadlines, panel size, evidence count, and the tally and outcome once resolved. No principals, no evidence.
- `get_reliability`, `get_arbitrator`, `list_arbitrators`, `get_fees`, `list_allowed_ledgers` (the last two also for the anonymous principal).

The ledger is public too: each deal's escrow subaccount is derived from the deal id alone (`subaccounts.rs`), so the deposits into it and the payouts out of it, with their accounts and amounts, can be read from the ledger by anyone.

### Reliability score and limits on new principals

`get_reliability(principal)` reports how a principal's concluded deals went, and `create_deal` checks it. The rules and their constants live in `services/reliability.rs`. It counts every deal where the principal is the payer or the recipient, whoever created it:

| Outcome                                                     | Counts for                                                            |
| ----------------------------------------------------------- | --------------------------------------------------------------------- |
| `Settled`, `Refunded`, `Aborted`                            | Both parties, in their favour.                                        |
| `ArbitratedSettled` decided by the panel                    | The recipient (prevailed) in its favour, the payer (lost) against it. |
| `ArbitratedRefunded` decided by the panel                   | The payer (prevailed) in its favour, the recipient (lost) against it. |
| `ArbitratedSettled` / `ArbitratedRefunded` withdrawn        | Both parties, in their favour: they agreed on the outcome.            |
| `Rejected` by the counterparty                              | The creator, against it. The party that rejected is not affected.     |
| `Created`, `Funded`, `Disputed`, `Cancelled`, self-rejected | Nobody.                                                               |

`positive` is the count in the principal's favour, `concluded` the count in its favour or against it, and `score` is `positive * 100 / concluded`, or `None` below `MIN_CONCLUDED_DEALS` concluded deals.

`create_deal` applies it to the caller:

- With no score yet, the caller may have at most `MAX_OPEN_DEALS_WITHOUT_HISTORY` open (non-terminal) deals it created, else `TooManyActiveDeals { max }`. A new identity costs nothing, so this stops it from opening many deals before anyone can judge it.
- With a score below `MIN_RELIABILITY_PERCENT`, it is refused with `ReliabilityTooLow`.
- Otherwise it may have up to `validation::MAX_ACTIVE_DEALS_PER_PRINCIPAL` open deals it created, else `TooManyActiveDeals { max }`.

The score does not weigh deals by amount: the canister has no common price across tokens.

### Node provider visibility

> **Important:** On the Internet Computer, node providers have access to the raw state of canisters running on their subnet. This means that any unencrypted data stored in a canister (including claim codes, deal amounts, and participant principals) is technically readable by node operators.
>
> **Implications:**
>
> - A malicious node operator could read a claim code from canister state and front-run a legitimate recipient's claim.
> - This is an **inherent property of the IC's current architecture**, not specific to this canister.
> - For the **tip flow** (payer → unknown recipient via QR code), the claim code is a bearer token. This makes tips fundamentally vulnerable to node-level snooping, though the attack window is limited by expiry deadlines and the small amounts typical of tips.
> - For **deals between known parties** (both payer and recipient specified), the claim code is not required: authentication is based on the caller's principal, which is cryptographically verified. These deals are **not vulnerable** to node-level claim code extraction.
>
> **Mitigations (defense in depth):**
>
> | Mitigation                                                                                                                    | Effect                                                                   |
> | ----------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------ |
> | A short expiry, chosen by whoever creates the tip                                                                             | Reduces the attack window                                                |
> | Recipient binding when possible                                                                                               | Eliminates bearer-token risk entirely                                    |
> | A small amount: the canister sets a minimum, no maximum                                                                       | Limits exposure per tip                                                  |
> | [VetKeys](https://internetcomputer.org/docs/building-apps/network-features/encryption/vetkeys) (threshold encryption, future) | Would allow encrypting claim codes so node providers see only ciphertext |
>
> **Bottom line:** for anonymous tips to strangers, the claim code is a bearer token with an inherent node-level risk bounded by short expiry and small amounts. For deals between known parties, principal-based authentication eliminates this risk entirely.

## Public API

### Escrow update methods

| Method                          | Description                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| ------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `create_deal(CreateDealArgs)`   | Create a new deal AND deposit everything the creator owes via ICRC-2 (caller must have pre-approved). The ledger must be one of `list_allowed_ledgers()` (by default ICP, TESTICP, ckBTC, ckETH and ckUSDC, listed in `DEFAULT_LEDGERS`), else `UnsupportedAsset`. Tip: pulls `amount` (no creation fee, no dispute reserve: a tip cannot be disputed), status → `Funded`. 3a payer-creator: pulls `amount + DC/2 + creation_fee`, status → `Created`. 3b recipient-creator: pulls `DC/2 + creation_fee`, status → `Created`. `creation_fee` lands in the treasury subaccount; everything else in the deal subaccount. Returns `DealView` with the claim code.                                                                                                                                                  |
| `accept_deal(AcceptDealArgs)`   | Tip: claim with `claim_code`, settle immediately; the claimer is bound as recipient with the landed payout, so a failed payout leaves the tip claimable, and an unanswered one can only be retried by its claimer. Bound deal: routes to `sign_yes` for the recipient; only settles when the payer also signs `Yes`, or at expiry if the deal's `expiry_policy` counts the payer's silence as `Yes` (the default, `ReleaseToRecipient`).                                                                                                                                                                                                                                                                                                                                                                        |
| `sign_yes(FundDealArgs)`        | Bound payer or recipient records a `Yes` settlement signature. Triggers the tally: BothYes → `Settled`; one party still `Empty` → deal stays `Funded`; payer-`Yes` × recipient-`No` → auto-`Disputed`. Latest-wins while `Funded`. Rejects tip flows + post-expiry calls.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `sign_no(FundDealArgs)`         | Bound payer or recipient records a `No` settlement signature. BothNo → `Aborted` (refund payer); one party still `Empty` → deal stays `Funded`; payer-`No` × recipient-`Yes` → auto-`Disputed`. Same caller / tip / expiry semantics as `sign_yes`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `reclaim_deal(ReclaimDealArgs)` | Tip: payer refund after expiry (legacy behaviour). Bound deal: routes through the same expiry dispatch as the sweep, so the deal's `expiry_policy` decides: on silence the default `ReleaseToRecipient` settles to the recipient (NOT a refund to the payer), `RefundToPayer` aborts and refunds the payer, `OpenDispute` opens a dispute.                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `cancel_deal(CancelDealArgs)`   | Either party cancels a deal that hasn't reached `Funded` yet (status `Created`). The creator's create-time deposit is refunded back to them minus one outgoing ledger fee. `creation_fee` stays in the treasury (forfeited). On a deal that `create_deal` itself cancelled and could not refund, it returns the creator's recorded deposit (never more) minus one ledger fee; a second call moves nothing. A counterparty deposit whose `consent_deal` reply was lost is returned too, when the subaccount balance shows it landed. The payer's return is recorded on the deal (`pending_payout`) before the recipient's is sent, so a retry of the same call after a failed recipient return sends only that one. Money the deal does not record, such as tokens sent to the subaccount directly, stays there. |
| `consent_deal(ConsentDealArgs)` | Counterparty consent, which ALSO deposits what they owe (3a recipient: `DC/2`; 3b payer: `amount + DC/2`). Auto-flips status from `Created` to `Funded` once both consents are `Accepted`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `reject_deal(RejectDealArgs)`   | Reject a deal's terms before it reaches `Funded`. Same refund semantics as `cancel_deal`: creator's deposit returned, `creation_fee` stays in treasury.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `process_expired_deals(limit)`  | Batch-dispatch up to `limit` expired funded deals. Tips refund to payer; bound deals fill in any missing signature as their `expiry_policy` says, run the tally and settle / abort / open-dispute accordingly. Idempotent. Skips deals in `Disputed` state.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |

### Dispute & arbitrator methods

| Method                                  | Description                                                                                                                                                                                                                                                                                                          |
| --------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `open_dispute(OpenDisputeArgs)`         | Either bound party of a `Funded` deal opens a dispute. Selects a randomly-weighted arbitrator panel via `raw_rand`. Deal transitions `Funded → Disputed`.                                                                                                                                                            |
| `submit_evidence(SubmitEvidenceArgs)`   | Party of the deal or arbitrator on the panel submits evidence (note + off-canister URL + SHA-256 hash) during the Evidence phase, up to `MAX_EVIDENCE_PER_SUBMITTER` pieces each.                                                                                                                                    |
| `cast_vote(CastVoteArgs)`               | Active arbitrator on the panel votes `ConcludedCorrectly` / `IncorrectlyConcluded` / `Abstain`. Allowed during the open voting window. Latest-wins.                                                                                                                                                                  |
| `finalize_dispute(FinalizeDisputeArgs)` | A party of the deal or an arbitrator on the panel can trigger after `voting_deadline_ns` (others get `NotAuthorised`; the housekeeping sweep finalizes due disputes on its own). Tallies, fans out per-arbitrator fees, transfers prevailing-party payout, flips deal to `ArbitratedSettled` / `ArbitratedRefunded`. |
| `withdraw_dispute(WithdrawDisputeArgs)` | Out-of-band settlement during the Evidence phase. Either party proposes an outcome; resolution fires when both proposals match. Arbitrators receive a reduced fee (`withdraw_fee_pct`, default 25%).                                                                                                                 |
| `deregister_arbitrator()`               | Self-deregister (opt-out). In-flight assignments still honoured (non-vote counts as `Abstain` at finalize). To re-enter the pool requires admin re-registration.                                                                                                                                                     |

### Dispute & arbitrator queries

| Method                                  | Description                                                                                                                                                                                                                                                                                 |
| --------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `get_dispute(dispute_id)`               | Full dispute view. Caller must be a party of the parent deal or an arbitrator on the panel. Until the dispute is `Resolved` an arbitrator sees only their own vote and a party sees none (other votes come back as `None`); the same holds for every endpoint that returns a `DisputeView`. |
| `get_public_dispute(dispute_id)`        | Reduced public view, no party / panel principals, no evidence URLs. Tally + outcome are revealed only after the dispute reaches `Resolved` (phase-gated disclosure).                                                                                                                        |
| `list_my_disputes(ListMyDisputesArgs)`  | Paginated reverse-chronological list of disputes the caller is involved with (party or arbitrator on the panel). Optional `phase` filter.                                                                                                                                                   |
| `get_arbitrator(principal)`             | Returns the arbitrator profile for `principal`, or `None` if unregistered. Public read.                                                                                                                                                                                                     |
| `list_arbitrators(ListArbitratorsArgs)` | Paginated arbitrator list with optional `status` and `min_score` filters.                                                                                                                                                                                                                   |

### Escrow query methods

| Method                                     | Description                                                                                                                                                                                             |
| ------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `get_deal(deal_id)`                        | Full deal view including claim code. Caller must be the creator, the payer, the recipient or an arbitrator on the panel of its dispute.                                                                 |
| `list_my_deals(ListMyDealsArgs)`           | Paginated deals the caller created, pays or receives, newest first.                                                                                                                                     |
| `get_claimable_deal(deal_id, claim_code?)` | Reduced view for claim/share-link pages. No claim code, no payer. The deal's creator and parties may read it; anyone else must pass the claim code (`MissingClaimCode` / `InvalidClaimCode` otherwise). |
| `get_escrow_account(deal_id)`              | Returns the escrow `Account` (canister principal + deal subaccount). Caller must be the creator, the payer or the recipient.                                                                            |
| `get_fees()`                               | The fee schedule: escrow and creation fee as multiples of the deal ledger's `icrc1_fee`, arbitration bps and minimum, withdraw percentage. Public.                                                      |
| `list_allowed_ledgers()`                   | The ICRC ledgers `create_deal` accepts, as canister ids; symbol, decimals and fee are read from each ledger. Public.                                                                                    |
| `get_reliability(principal)`               | Reliability score of any principal as payer or recipient. See [Reliability score](#reliability-score-and-limits-on-new-principals).                                                                     |

> **Note:** All escrow endpoints reject anonymous callers (`caller_is_not_anonymous` guard), except the two public fee queries.

### ICRC-7 NFT queries (open, no auth required)

Every deal is a non-fungible token. Ownership follows deal lifecycle: the payer owns the token until `Settled` or `ArbitratedSettled`, at which point the recipient becomes the owner. Token metadata carries no parties, amount, title or note: see [What is public](#what-is-public).

| Method                                 | Description                                                   |
| -------------------------------------- | ------------------------------------------------------------- |
| `icrc7_name()`                         | Collection name: `"Escrow Deals"`.                            |
| `icrc7_symbol()`                       | Collection symbol: `"ESCROW"`.                                |
| `icrc7_description()`                  | Human-readable description of the collection.                 |
| `icrc7_logo()`                         | Collection logo (currently `None`).                           |
| `icrc7_total_supply()`                 | Total number of deal NFTs minted (one per deal).              |
| `icrc7_supply_cap()`                   | Maximum supply cap (`None` = unlimited).                      |
| `icrc7_collection_metadata()`          | Collection-level ICRC-16 metadata map.                        |
| `icrc7_token_metadata(token_ids)`      | Per-token public metadata: name, status, asset, token symbol. |
| `icrc7_owner_of(token_ids)`            | Owner account for each token ID.                              |
| `icrc7_balance_of(accounts)`           | Number of deal NFTs owned by each account.                    |
| `icrc7_tokens(prev, take)`             | Paginated token IDs in ascending order.                       |
| `icrc7_tokens_of(account, prev, take)` | Paginated token IDs owned by a specific account.              |
| `icrc7_max_query_batch_size()`         | Max batch size for metadata/owner queries (100).              |
| `icrc7_max_update_batch_size()`        | Max batch size for transfer calls (`None`).                   |
| `icrc7_default_take_value()`           | Default page size for token listing (50).                     |
| `icrc7_max_take_value()`               | Max page size for token listing (500).                        |
| `icrc7_max_memo_size()`                | Max memo size (`None`).                                       |
| `icrc7_atomic_batch_transfers()`       | Whether batch transfers are atomic (`None`).                  |
| `icrc7_tx_window()`                    | Transaction dedup window (`None`).                            |
| `icrc7_permitted_drift()`              | Permitted time drift (`None`).                                |

### ICRC-7 transfer (always rejected)

| Method                 | Description                                                                            |
| ---------------------- | -------------------------------------------------------------------------------------- |
| `icrc7_transfer(args)` | Always returns `GenericError`: ownership is managed through escrow operations instead. |

### ICRC-10 supported standards

| Method                         | Description                     |
| ------------------------------ | ------------------------------- |
| `icrc10_supported_standards()` | Returns `ICRC-7` and `ICRC-10`. |

### Admin methods

All controller-only.

| Method                              | Description                                                                                                                                                                                                                                            |
| ----------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `config()`                          | Read canister configuration.                                                                                                                                                                                                                           |
| `update_config(Config)`             | Update canister configuration.                                                                                                                                                                                                                         |
| `admin_add_allowed_ledger(args)`    | Accept a new ICRC ledger by its canister id. Idempotent. No release needed: nothing else about the token is stored. At most `MAX_ALLOWED_LEDGERS` (in `validation.rs`), which keeps the config an upgrade saves bounded.                               |
| `admin_remove_allowed_ledger(args)` | Stop accepting a ledger for new deals. Idempotent; existing deals on it are unaffected.                                                                                                                                                                |
| `admin_register_arbitrator(args)`   | Register `args.principal` as an arbitrator (curated registration). Idempotent; reactivates `Suspended` / `Deregistered` profiles. Validators reject anonymous + the canister's own principal.                                                          |
| `admin_set_arbitrator_status(args)` | Set an arbitrator's status (`Active` ↔ `Suspended` ↔ `Deregistered`). All transitions allowed; self-transitions are no-op success. `Deregistered → Active` reactivates a previously-removed profile.                                                   |
| `admin_treasury_balance(args)`      | Returns the live `icrc1_balance_of` of the canister-owned treasury subaccount for the requested asset. Every bound deal's `creation_fee` accumulates here.                                                                                             |
| `admin_treasury_withdraw(args)`     | Drains `amount` of `asset` from the treasury subaccount via `icrc1_transfer` to the supplied destination `Account`. Caller is responsible for sizing `amount` against the live balance. A retry with the same optional `created_at_time_ns` pays once. |
| `admin_collect_escrow_fees(args)`   | Moves what concluded deals left in their subaccounts (the `escrow_fee`) to the treasury subaccount on each deal's own ledger, `args.limit` deals per call (at most 50). Repeating it moves nothing twice.                                              |

## Deal lifecycle

### Status

| Status               | Description                                                                                                                                                                                                                                                      |
| -------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Created`            | Deal exists, possibly waiting for counterparty consent.                                                                                                                                                                                                          |
| `Funded`             | Tokens locked in escrow. For bound deals, awaiting both parties' settlement signatures (or expiry, where the deal's `expiry_policy` fills in a missing one).                                                                                                     |
| `Settled`            | Funds released to recipient. Reached when both parties signed `Yes` (or a missing signature counted as `Yes` at expiry under the default `ReleaseToRecipient` policy), or when a tip was claimed via `accept_deal`. Terminal.                                    |
| `Refunded`           | Funds returned to payer. Reached on tip expiry (no claimer), or via the legacy manual `reclaim_deal` path on a tip. Terminal.                                                                                                                                    |
| `Aborted`            | Both parties signed `No` on a `Funded` bound deal (or a missing signature counted as `No` at expiry under the `RefundToPayer` policy): agreement that the off-chain part didn't happen. Funds refunded to payer using the same fee math as `Refunded`. Terminal. |
| `Cancelled`          | Creator or counterparty cancelled before funding. Terminal.                                                                                                                                                                                                      |
| `Rejected`           | Counterparty refused the deal terms before funding. Terminal.                                                                                                                                                                                                    |
| `Disputed`           | A dispute is open on the deal. Funds remain in the escrow subaccount; expiry sweep skips it.                                                                                                                                                                     |
| `ArbitratedSettled`  | Dispute resolved with a `ConcludedCorrectly` outcome (panel majority CC, or out-of-band withdrawal agreement). Funds released to recipient. Terminal.                                                                                                            |
| `ArbitratedRefunded` | Dispute resolved with an `IncorrectlyConcluded` outcome (panel majority IC, or out-of-band withdrawal agreement). Funds refunded to payer. Terminal.                                                                                                             |

`Aborted`, `Refunded`, and `ArbitratedRefunded` all return funds to
the payer, and the status records WHY the deal didn't settle: mutual
`No` signatures, expiry on a tip with no claimer, or a dispute that
resolved against the recipient respectively. The first two share the
same fee math; an arbitrated refund pays the panel out of the reserves
and no `escrow_fee` (see [Fee accounting](#fee-accounting)).

### Consent

| Consent    | Description                    |
| ---------- | ------------------------------ |
| `Pending`  | Party hasn't responded yet     |
| `Accepted` | Party agrees to the deal terms |
| `Rejected` | Party refuses the deal terms   |

### State machine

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
                                                                ├─ no majority ──▶ Disputed (silent arbitrators replaced, new round)
                                                                └─ withdrawn ────▶ ArbitratedSettled / ArbitratedRefunded

EXPIRY (bound deal):     expiry_policy fills in Empty signatures → re-tally → Settled / Aborted / Disputed
EXPIRY (tip):            refund payer → Refunded (also via manual reclaim_deal)
```

`Settled`, `Refunded`, `Aborted`, `Cancelled`, `Rejected`, `ArbitratedSettled`, and `ArbitratedRefunded` are terminal states. `Disputed` is non-terminal: funds stay in escrow until the dispute resolves.

> **Two-signature tally:** For bound deals, settlement is driven by per-party signatures (`Yes` / `No`) recorded via `sign_yes` / `sign_no` (or via `accept_deal` for the recipient, which routes through `sign_yes`). The tally fires on each call: both `Yes` → `Settled`; both `No` → `Aborted`; mixed → auto-`Disputed`; one party still `Empty` → deal stays `Funded`. Once the payout is under way the outcome stands, also when the reply of the ledger was lost: the same signature again finishes the payout, a different one and `open_dispute` are refused.

> **Expiry policy:** A repeating timer (every 5 minutes) sweeps expired funded deals via `process_expired_deals`. For tips it refunds the payer (legacy behaviour: a tip has no signatures, and silence on a tip means no taker). For bound deals it applies the deal's `expiry_policy`, chosen at `create_deal`, to any `Empty` signature: the default, `ReleaseToRecipient`, counts it as `Yes`; `RefundToPayer` counts it as `No`; `OpenDispute` sends any silence to a panel. A signature a party already gave always stands. Then it runs the same tally + dispatch as `sign_*`, so silence means "release to recipient" only under the default policy. The `reclaim_deal` endpoint on bound deals routes through the same dispatcher, so a payer calling `reclaim_deal` after expiry on an unsigned bound deal gets what the policy says: under the default that is a settlement to the recipient, not a refund to themselves. Both paths are idempotent. The sweep skips deals in `Disputed` state. Each call handles at most `MAX_EXPIRED_BATCH` deals (in `services/expiry.rs`) and starts after the last deal of the previous call, so deals whose payout keeps failing do not hold back the others.

> **Automatic dispute finalize:** A second repeating timer (every 5 minutes) auto-finalises disputes whose `voting_deadline_ns` has passed. Per-dispute errors are swallowed so a single failure (e.g. ledger temporarily unreachable) doesn't block the sweep: it gets retried on a later cycle, and each cycle starts after the last dispute of the previous one so failing disputes do not hold back the others. The two sweeps share the re-entrancy-guard pattern but use independent flags so they can interleave.

### Flows

> **Visual reference:** every flow below has a sequence + state diagram in [`docs/flows/`](../../docs/flows/): start there if you want a picture.

**Tip flow** (payer → unknown recipient): no signatures, claim-code based unilateral settle. Payer commits everything at create time. Visual: [`docs/flows/tip.md`](../../docs/flows/tip.md).

1. Payer pre-approves `amount + LF`, calls `create_deal({ recipient: None, … })` → canister pulls funds, status → `Funded`.
2. QR / link shared (contains `deal_id + claim_code`).
3. Recipient claims with `accept_deal(claim_code)` → `recipient_consent = Accepted`, `Settled`.
4. (Or: expiry hits with no claimer → `Refunded`.)

**Two-party deal: payer-creator (3a)**: payer commits everything at create; recipient consent deposits their reserve and auto-flips to `Funded`; two-signature tally drives the outcome. Visual: [`docs/flows/payer-creator.md`](../../docs/flows/payer-creator.md).

1. Payer pre-approves `amount + DC/2 + creation_fee + 2*LF`, calls `create_deal({ recipient: Some(R), … })` → canister pulls everything (`amount + DC/2` to deal subaccount, `creation_fee` to treasury subaccount). Status `Created`. `payer_consent = Accepted`, `recipient_consent = Pending`.
2. Recipient pre-approves `DC/2 + LF`, calls `consent_deal(deal_id)` → canister pulls `DC/2`. Status auto-flips `Created → Funded`. Both consents `Accepted`.
3. Each party records a settlement signature via `sign_yes` / `sign_no` (or recipient via `accept_deal`, which routes to `sign_yes`).
4. The tally on each call decides the outcome:
   - both `Yes` → `Settled` (recipient paid)
   - both `No` → `Aborted` (payer refunded)
   - mixed → auto-`Disputed` (panel arbitration)
   - one still `Empty` → deal stays `Funded`; wait for the other party or expiry
5. At expiry the deal's `expiry_policy` fills in any `Empty` signature (`ReleaseToRecipient`, the default: `Yes`; `RefundToPayer`: `No`; `OpenDispute`: any silence opens a dispute), explicit votes preserved, then re-tally.

**Invoice flow: recipient-creator (3b)**: recipient commits at create; payer's consent deposits `amount + DC/2` and auto-flips to `Funded`. Visual: [`docs/flows/recipient-creator.md`](../../docs/flows/recipient-creator.md).

1. Recipient pre-approves `DC/2 + creation_fee + 2*LF`, calls `create_deal({ payer: Some(P), … })` → canister pulls `DC/2` to deal subaccount + `creation_fee` to treasury. Status `Created`. `recipient_consent = Accepted`, `payer_consent = Pending`.
2. Payer pre-approves `amount + DC/2 + LF`, calls `consent_deal(deal_id)` → canister pulls `amount + DC/2`. Status auto-flips `Created → Funded`. Both consents `Accepted`.
3. Same two-signature tally as above.

### Fee accounting

Every deal locks a [`DealFees`](./src/types/deal.rs) snapshot at `create_deal` time so subsequent admin `update_config` calls cannot retroactively change the agreed economics. The snapshot carries the escrow service fee, the per-party dispute reserve, the withdraw-fee percentage, the create-time ledger fee (record-only: every actual transfer re-queries the live `icrc1_fee`), and the anti-spam `creation_fee`. Next to it, `Deal.token` records the token's symbol, name and decimals as the ledger reported them at create time (one `icrc1_metadata` call), so the deal keeps what the parties saw even if the ledger later changes them; amounts stay in the ledger's base units.

If the ledger raises its fee after create, each transfer takes the live fee out of the amount it sends, so the party receiving it gets that much less; `escrow_fee` is unaffected.

Every transfer the canister sends carries a `created_at_time` and a memo: one byte naming the leg (`TransferLeg`) followed by the deal id, big-endian. Before a deal sends a retryable leg, it records it on the deal (`pending_transfer`, also in `DealView`): accounts, amount, the time taken at that first attempt and the subaccount balance just before. A retry resends exactly that transaction, whatever the live ledger fee now gives, and leaves the fee to the ledger, so the ledger answers `Duplicate` if the first attempt landed, which the canister takes as its success, instead of paying twice. The record is cleared once the outcome is stored. The canister assumes no transaction window: when the ledger refuses the recorded time as `TooOld`, the subaccount balance decides whether the first attempt landed; if not, the leg is sent anew, and if so, nothing is sent and the record stays for a check by hand. The deposits of `create_deal` and the escrow fee collection (whose record is the subaccount balance) take a fresh time on every call, and a treasury withdrawal uses the `created_at_time_ns` its caller passes.

On the post-funding terminal states reached without arbitration (`Settled`, `Refunded`, `Aborted`), the party the funds go to (the recipient on `Settled`, the payer otherwise) receives `amount − escrow_fee + its own dispute reserve − one ledger fee` in a single transfer, and the other party gets its dispute reserve back minus one ledger fee in a separate transfer. A tip has no bound counterparty, so only the first transfer happens. Arbitrated outcomes (`ArbitratedSettled`, `ArbitratedRefunded`) follow the dispute payout described in [`docs/flows/dispute.md`](../../docs/flows/dispute.md). The `escrow_fee` stays in the per-deal subaccount as the operator's share until a controller moves it to the treasury with `admin_collect_escrow_fees` (see [Treasury subaccount](#treasury-subaccount)). The `creation_fee` was already moved to the treasury subaccount at create time and is unaffected by terminal transitions.

| Field on `DealFees`         | What it locks                                                                                                                                                                                                                                                                                                                                                              |
| --------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `escrow_fee`                | Service fee charged when a funded deal ends without arbitration. `Config.escrow_fee_multiplier` (default 2) times the ledger's transfer fee at create time, so it follows each token's units.                                                                                                                                                                              |
| `creation_fee`              | Anti-spam fee paid by the creator at `create_deal` time on bound deals (recipient is `Some`). Routed to the canister-owned treasury subaccount. `Config.creation_fee_multiplier` (default 2) times the ledger's transfer fee at create time. Tip flows snapshot `0`. **Never refunded** on any terminal: the cost of having created a deal that consumed system resources. |
| `dispute_reserve_per_party` | Each party's half of the full dispute cost. Half of `compute_arbitration_fee(amount, DisputeConfig)` at create time, rounded up. Used by the two-sided reserve flow.                                                                                                                                                                                                       |
| `withdraw_fee_pct`          | Reduced arbitrator fee on out-of-band withdrawal resolution. Snapshot of `DisputeConfig.withdraw_fee_pct`.                                                                                                                                                                                                                                                                 |
| `ledger_fee_at_create`      | Record-only. The ledger's fee at the time of create, read with the token's metadata, never used for arithmetic.                                                                                                                                                                                                                                                            |

The min-amount check at `create_deal` rejects deals whose `amount` is too small to leave a positive remainder after all fee deductions, see `validation::validate_min_amount`.

### Treasury subaccount

The canister exposes a deterministic treasury subaccount (constructed from the `escrow-treasury` domain prefix; see `subaccounts::treasury_subaccount`) that accumulates every bound deal's `creation_fee` and, once collected, the `escrow_fee` of every concluded deal. Three controller-only endpoints manage it:

- `admin_treasury_balance({ asset })` returns the live `icrc1_balance_of` of the treasury for the requested asset.
- `admin_treasury_withdraw({ asset, to, amount, created_at_time_ns })` drains funds from the treasury via `icrc1_transfer`. To retry a withdrawal whose outcome is unknown, send it again with the same arguments and the same `created_at_time_ns`: within the ledger's transaction window the ledger recognises it and the call returns the first transfer's block instead of paying again. Left out, `created_at_time_ns` is the canister's current time.
- `admin_collect_escrow_fees({ limit })` moves the `escrow_fee` that concluded deals leave in their own subaccounts to the treasury. It checks up to `limit` deals per call (at most `MAX_FEE_COLLECTION_BATCH`, 50) in the post-funding terminal states reached without arbitration (`Settled`, `Refunded`, `Aborted`), starting after the last deal of the previous call and wrapping around. For each it reads the live balance of the deal subaccount and, when it is above the ledger fee, transfers the balance minus that fee to the treasury subaccount on the deal's own ledger, which empties the deal subaccount. Open, disputed, arbitrated, cancelled and rejected deals are never touched (an arbitrated payout charges no escrow fee, so what it leaves is the parties' dust), and the per-deal lock keeps it from running beside a payout. The ledger balance is the only record (nothing is written on the deal), so a second pass finds nothing to move. It returns how many deals it checked, each collected deal with its asset, amount and block index, and the deals it could not finish with the error.

All three are gated by `caller_is_controller`. Non-controller callers are rejected at the guard layer before the body runs.

## Module structure

| Module                       | Responsibility                                                                                                                                                   |
| ---------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `types/deal.rs`              | Internal `Deal`, `DealStatus` (incl. `Disputed` / `ArbitratedSettled` / `ArbitratedRefunded` / `Aborted`), `Consent`, `Signature`, `DealMetadata`, `DealFees`    |
| `types/dispute.rs`           | Internal `Dispute`, `DisputeId`, `DisputePhase`, `Vote`, `Evidence`, `PanelMember`, `DisputeOutcome`, `DisputeConfig`                                            |
| `types/arbitrator.rs`        | Internal `ArbitratorProfile`, `ArbitratorStatus`, `MIN_VOTES_FOR_SCORE`, `compute_score` helper                                                                  |
| `types/ledger_types.rs`      | ICRC-1/ICRC-2 Account and transfer types                                                                                                                         |
| `types/icrc7.rs`             | ICRC-7/ICRC-16 `Value` type, ownership helpers, metadata builders                                                                                                |
| `types/state.rs`             | `Config` (incl. `dispute_config: DisputeConfig`, fee multipliers, allowed ledgers)                                                                               |
| `api/deals/api.rs`           | Thin deal endpoint layer (delegates to services)                                                                                                                 |
| `api/deals/params.rs`        | Public argument structs (`CreateDealArgs`, `AcceptDealArgs`, …)                                                                                                  |
| `api/deals/results.rs`       | Public view structs (`DealView` (incl. `dispute: Option<DisputeId>`), `ClaimableDealView`)                                                                       |
| `api/deals/errors.rs`        | Typed `EscrowError` enum (incl. dispute / arbitrator variants)                                                                                                   |
| `api/disputes/api.rs`        | Dispute endpoints (`open_dispute`, `submit_evidence`, `cast_vote`, `finalize_dispute`, `withdraw_dispute`, `get_*`, `list_my_*`)                                 |
| `api/disputes/params.rs`     | Public dispute argument structs                                                                                                                                  |
| `api/disputes/results.rs`    | Public dispute view structs (`DisputeView`, `PublicDisputeView`, `DisputeTally`)                                                                                 |
| `api/arbitrators/api.rs`     | Public + self-service arbitrator endpoints (`deregister_arbitrator`, `get_arbitrator`, `list_arbitrators`). Admin-side registration lives in `api/admin/api.rs`. |
| `api/arbitrators/params.rs`  | Public arbitrator argument structs                                                                                                                               |
| `api/arbitrators/results.rs` | Public arbitrator result types                                                                                                                                   |
| `api/icrc7/api.rs`           | ICRC-7 NFT standard query/update endpoints + ICRC-10 supported standards                                                                                         |
| `api/admin/api.rs`           | Controller-only admin endpoints (`config`, `update_config`, arbitrator registry, treasury balance / withdraw, `admin_collect_escrow_fees`)                       |
| `services/deals/`            | Deal flows, one module per step: create, consent, signing (with the claim of a tip), expired, payout, termination, fees, queries                                 |
| `services/disputes/`         | Dispute lifecycle, one module per step: opening, evidence, voting, panel, fees, payout, finalize (with the auto-finalize sweep), withdrawal, queries             |
| `services/arbitrators.rs`    | Arbitrator registry service (register / deregister / get / list)                                                                                                 |
| `services/admin.rs`          | Controller-only treasury wrappers (`treasury_balance`, `treasury_withdraw`, `collect_escrow_fees`) for the canister-owned treasury subaccount                    |
| `services/expiry.rs`         | The expiry sweep: takes the expired deals in turn and has `services/deals/` end each one. Skips `Disputed`.                                                      |
| `services/housekeeping.rs`   | Two repeating timers: expiry sweep (every 5 min) + dispute auto-finalize (every 5 min), with independent re-entrancy guards                                      |
| `services/icrc7.rs`          | ICRC-7 service logic (token metadata, ownership, pagination, transfer rejection)                                                                                 |
| `services/reliability.rs`    | Reliability score as payer or recipient, and the open-deal limits `create_deal` applies (lower for principals without a score)                                   |
| `memory.rs`                  | Stable-memory layout, stable maps (deals + disputes + arbitrators), atomic ID allocation, `Config` save/restore, processing locks                                |
| `ledger.rs`                  | ICRC inter-canister call helpers (transfer, transfer_from, fee, raw_rand)                                                                                        |
| `subaccounts.rs`             | Deterministic deal subaccount derivation                                                                                                                         |
| `validation.rs`              | State transition, consent, dispute, evidence, and input validation                                                                                               |
| `guards.rs`                  | Caller authentication/authorization guards                                                                                                                       |

## Scalability & limitations

### Current storage model

Deals, disputes and arbitrators live in `ic-stable-structures` `StableBTreeMap`s, each in its own virtual memory of one `MemoryManager` (the `MemoryId` constants in `memory.rs` are the layout). The ID counters are `StableCell`s. Values are stored as Candid.

- **Upgrades** copy nothing but the small, bounded `Config`, which stays on the heap and is written to its own virtual memory by `pre_upgrade`. The cost of an upgrade no longer grows with the number of deals. `post_upgrade` reads `Config` back and re-arms the housekeeping timers.
- **Capacity** is the stable memory budget of the subnet, not the Wasm heap.
- **Reads** decode each entry from stable memory. Single-deal access is cheap. The calls that need one principal's deals or the due ones read secondary indexes kept in stable memory next to the deals: `list_my_deals` and `list_my_disputes` decode only the caller's deals and disputes, `icrc7_balance_of`, `icrc7_tokens_of` and the per-creator open-deal count read keys only, the reliability score reads counters kept up to date at each write, the expiry sweep reads a queue of the `Funded` deals ordered by expiry, and the auto-finalize sweep decodes only the open disputes. The escrow fee collection still walks every concluded deal by design: any of them may receive tokens again.
- **Growth**: closed deals are never pruned, so the deal map and the indexes keep growing. Archiving concluded deals (to an ICRC-3 log or an archive canister) would bound the live maps; it is not done yet.
- **Schema changes**: a new field on a stored type must be `Option<T>` (old entries decode it as `None`) or ship with a reinstall. See [`docs/ai/backend/patterns.md`](../../docs/ai/backend/patterns.md#stable-storage-and-upgrades).

### ICRC-7 does not shard token state

The ICRC-7 standard defines a **query interface** for non-fungible tokens, but it has **no built-in mechanism for sharding or archiving token state** across multiple canisters. All token ownership and metadata lives in the single canister that implements the standard.

ICRC-3 (the transaction log standard used by ICRC-1 and ICRC-7 ledgers) only archives the **transaction history** (the append-only log of mints, transfers, and burns), not the live token data. So even with ICRC-3, the ownership map and metadata for every token must fit inside one canister.

This is a known limitation of the current IC NFT ecosystem. There is no standardized cross-canister NFT sharding protocol.

### Scaling roadmap

The following steps are listed in order of increasing effort and capacity:

| Phase | Change                                  | Capacity                      | Effort |
| ----- | --------------------------------------- | ----------------------------- | ------ |
| 0     | `BTreeMap + stable_save` (replaced)     | ~4-8 M deals                  | Done   |
| 1     | `ic-stable-structures` `StableBTreeMap` | ~100 M+ deals (stable memory) | Done   |
| 2     | Separate ICRC-7 deal ledger canister    | Same, but isolates concerns   | Medium |
| 3     | Sharded deal ledger (router + shards)   | Effectively unbounded         | High   |

**Phase 1** is in place: `StableBTreeMap` stores deals directly in stable memory, eliminating the serialize-everything-on-upgrade bottleneck and giving access to the full stable memory budget (up to hundreds of GB on some subnets). The `memory.rs` accessor API (`get_deal`, `with_deal`, `with_deals`) kept callers apart from the storage backend.

**Phase 2** extracts the deal ledger into a standalone canister with its own memory and cycles budget. The escrow canister would make inter-canister calls to the deal ledger for every deal operation. This adds ~1–2 s of latency per call but cleanly separates escrow logic from token storage.

**Phase 3** introduces manual sharding: a thin router canister maps token-ID ranges to multiple shard canisters, each implementing ICRC-7 independently. Aggregation queries (`balance_of`, `tokens_of`) fan out across shards and merge results. This is complex and not standardized, but it removes the single-canister ceiling entirely.

> **Bottom line:** with Phase 1 alone, the canister can comfortably support hundreds of millions of deals. Phases 2–3 are only needed at truly massive scale or when operational isolation is desired.

## Future expansion

The design is structured to accommodate the following without breaking changes:

### State history / audit trail via ICRC-3

The `Deal` struct intentionally stores only the **current state**, not a history of transitions. A full audit trail (who changed what, when, and from which state) is deferred to the ICRC-3 transaction log standard, which is purpose-built for this:

- **ICRC-3** defines an append-only, tamper-evident transaction log for ICRC-7 tokens. Each state transition (create, fund, consent, settle, refund, reject) would be recorded as a transaction entry with the caller's principal, timestamp, and previous/new status.
- This aligns with Phase 2 of the [scaling roadmap](#scaling-roadmap): when the deal ledger is extracted into a dedicated canister, ICRC-3 logging comes naturally as part of its standard interface.
- Keeping history **out** of the `Deal` struct has deliberate benefits:
  - **Privacy**: the audit trail can have separate access control from the deal itself (e.g. visible only to arbiters during disputes, not to both parties by default).
  - **Scalability**: the `Deal` struct stays fixed-size, which is critical for the `StableBTreeMap` migration (Phase 1). An inline `Vec<Transition>` would grow unboundedly with dispute back-and-forth.
  - **Standards compliance**: no custom storage format: the ICRC-3 log is interoperable with any IC tooling that supports the standard.

Until ICRC-3 is implemented, the existing `updated_at_ns` / `updated_by` fields on `Deal`, plus the `payer_signature` / `recipient_signature` snapshot (which records each party's last vote), provide a lightweight last-modified record. The `DealStatus` + `Consent` + `Signature` fields together fully describe the current state. A temporary `BTreeMap<DealId, Vec<StateTransition>>` audit log can be added as an intermediate step if needed before the full ICRC-3 integration.

### Disputes and resolution (implemented)

Dispute resolution is fully implemented:

- `DealStatus` gained `Disputed`, `ArbitratedSettled`, `ArbitratedRefunded` variants.
- `Deal` gained `dispute: Option<DisputeId>` linking to the optional dispute record.
- A parallel arbitrator pool (`ArbitratorProfile` keyed by principal) with **admin-curated registration** (controllers add arbitrators via `admin_register_arbitrator`; arbitrators can self-opt-out via `deregister_arbitrator`), score-weighted random panel selection, and admin status moderation via `admin_set_arbitrator_status`. Admin-curated registration (rather than permissionless self-registration) prevents Sybil flooding during the bootstrap window. Each profile records `registered_by` for audit.
- Five new lifecycle endpoints: `open_dispute`, `submit_evidence`, `cast_vote`, `finalize_dispute`, `withdraw_dispute`.
- Out-of-band settlement (`withdraw_dispute`) lets parties resolve in the Evidence phase with a reduced arbitrator fee.
- A second housekeeping timer auto-finalises disputes whose voting deadline has passed.
- The expiry sweep skips `Disputed` deals so a deal mid-arbitration cannot be auto-refunded out from under the panel.
- `count_active_deals_for` treats the arbitrated terminals like their unilateral counterparts. The reliability score counts an outcome the panel decided against the party that lost it (see [Reliability score](#reliability-score-and-limits-on-new-principals)).
- All knobs (`panel_size`, `min_panel_size`, `max_panel_size`, `evidence_window_ns`, `voting_window_ns`, `arbitration_fee_bps`, `arbitration_min_fee`, `withdraw_fee_pct`, `min_arbitrator_score`) live on `Config::dispute_config: DisputeConfig` and are admin-tunable via `update_config`. `max_panel_size` cannot exceed `PANEL_SIZE_CEILING` (in `types/dispute.rs`), which keeps the evidence of a dispute bounded.
- **Per-deal panel-size override:** the deal creator can pin `CreateDealArgs.panel_size: Option<u32>` to lock a specific panel size into the deal terms, bounded by `[DisputeConfig.min_panel_size, DisputeConfig.max_panel_size]`. `None` falls back to the canister default at `open_dispute` time. The locked value persists across subsequent `update_config` changes: admin can't retroactively grow or shrink panels for existing deals. Out-of-range or even values return `EscrowError::PanelSizeOutOfRange { min, max, got }` carrying the offending value alongside the active range.
- **Waiting for arbitrators:** when the expiry sweep cannot open a dispute because too few arbitrators can fill the deal's panel, the deal stays `Funded`, `Deal.awaiting_arbitrators_since_ns` records the first attempt, and the sweep retries on every round with the deal's panel size (its locked `panel_size`, or the canister default at that attempt when it has none) until enough arbitrators are registered. The panel is never shrunk below that.

### Multi-asset / multi-ledger

The per-deal settlement currency is captured by an `Asset` enum (`src/types/asset.rs`): today carrying only `Asset::Icrc(Principal)` for ICRC-1/-2 ledgers, but with the variant shape ready to absorb future settlement domains (EVM ERC-20 / native EVM, Solana SPL, …) as backward-compatible Candid variant additions. `ledger.rs` provides a small abstraction layer around ICRC calls; service code calls `asset.as_icrc()?` to dispatch to it. Adding a new variant is a typed-error-returning extension at every existing site (`EscrowError::UnsupportedAsset`) plus a new ledger-helper module, no structural change to the storage / state-machine.

### Scheduled / instalment payments

Add a `parent_deal_id: Option<DealId>` to `Deal` for parent ↔ child relationships. A future `schedule.rs` module can generate child deals from a parent template and release them on a timer, using the same subaccount and ledger helpers.

### Pluggable resolvers

Introduce a `Resolver` trait or enum (`Admin`, `Oracle(Principal)`, `DaoVote { ... }`) stored on the deal. Resolution logic can dispatch on this field, keeping the core state machine unchanged. The arbitrator pool is the first concrete instance of this pattern.

### Storage at scale

See the [Scalability & limitations](#scalability--limitations) section for the full analysis and phased roadmap. Phase 1 (`StableBTreeMap`) is in place; the `memory.rs` accessor API keeps the later phases transparent to callers.

### Deal ledger: deals as ICRC-7 NFTs (implemented)

Each deal is exposed as a non-fungible token via the **ICRC-7** standard query interface. The canister natively implements all ICRC-7 query methods plus ICRC-10 supported-standards discovery. Ownership follows deal lifecycle: the payer owns the token until settlement, at which point the recipient becomes the owner.

Direct `icrc7_transfer` calls are rejected: ownership transitions are managed exclusively through escrow operations (`accept_deal`, `sign_yes` / `sign_no`, `reclaim_deal`, etc.).

| Deal concept                                                       | ICRC-7 equivalent                                            |
| ------------------------------------------------------------------ | ------------------------------------------------------------ |
| `create_deal`                                                      | `icrc7_mint`: mint a new NFT with deal metadata              |
| `accept_deal` (tip) / `sign_yes` (bound deal both-yes tally)       | `icrc7_transfer`: transfer the NFT from payer to recipient   |
| Terminal states (`Settled`, `Refunded`, `Aborted`, `Cancelled`, …) | `icrc7_burn` or metadata update marking the token as settled |
| Public deal details (name, status, asset, token symbol)            | Token metadata fields (ICRC-16 value map)                    |
| Deal history / audit trail                                         | ICRC-3 transaction log (built into compliant ledgers)        |

**Next steps:** extracting the deal ledger into a dedicated canister and adding ICRC-3 transaction logging. See Phase 2 and Phase 3 in the [scaling roadmap](#scaling-roadmap).

**Open challenges:**

- ICRC-7 does not standardize metadata _updates_ after minting; status transitions would require a custom extension method on the deal ledger (e.g. `update_deal_status`).
- The deal ledger canister itself must be upgradeable and its cycles balance managed.
- There is no standardized ICRC protocol for NFT sharding across multiple canisters.
