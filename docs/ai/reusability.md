# Reusability catalog

Search here before writing a helper, a type or a constant (rule 4). Add what you create that others
could use, in the same pull request.

## Canister helpers (`src/escrow/src/`)

### Storage, `memory.rs`

What each accessor guarantees is in
[`backend/patterns.md`](backend/patterns.md#storage-the-with_deal-accessor-pattern).

| Item                                                                                                                         | What it does                                                 |
| ---------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------ |
| `insert_new_deal`, `insert_new_dispute`                                                                                      | Allocate the id and store. The only way to create one.       |
| `get_deal`, `get_dispute`, `get_arbitrator`                                                                                  | Read one, decoded.                                           |
| `with_deal`, `with_dispute`, `with_arbitrator`                                                                               | Read, change and write back in one step, indexes included.   |
| `with_deals`, `with_arbitrators`                                                                                             | Read-only access to a whole map.                             |
| `deal_ids_of`, `deal_ids_owned_by`, `count_deals_owned_by`, `count_active_deals_for`, `dispute_ids_of`, `reliability_counts` | Index readers: one principal's data without a scan.          |
| `next_expired_batch`, `next_dispute_batch`, `next_fee_batch`                                                                 | The next batch of a sweep, taken in turn.                    |
| `lock_deal`                                                                                                                  | The per-deal lock, released when its `DealLock` guard drops. |

### Ledger calls, `ledger.rs`

| Item                                             | What it does                                                            |
| ------------------------------------------------ | ----------------------------------------------------------------------- |
| `send_deal_transfer`                             | Sends a leg of a deal that a retry can never pay twice.                 |
| `send_deal_payout`, `PayoutSize`, `PaidTransfer` | The same, for a flow that accounts for the ledger fee of each transfer. |
| `transfer`, `transfer_from`                      | One-shot transfers, for flows that keep their own record.               |
| `TransferKey`                                    | The `created_at_time` and memo of a transfer.                           |
| `recorded_transfer_landed`                       | Whether a transfer with a lost reply landed, judged from the balance.   |
| `amount_after_fee`, `payout_within_balance`      | What a balance can send once the ledger takes its fee.                  |
| `balance_of`, `fee`, `token_metadata`            | Live reads from a ledger.                                               |
| `raw_rand`                                       | 32 random bytes from the management canister.                           |

### Rules, `validation.rs`

| Item                                                                                                                                                                       | What it does                                                    |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------- |
| `validate_can_*`                                                                                                                                                           | One gate per state-machine edge.                                |
| `validate_create`, `validate_metadata`, `validate_min_amount`, `validate_min_tip_amount`, `validate_panel_size_choice`, `validate_expiry_policy_choice`, `resolve_parties` | The arguments of `create_deal`.                                 |
| `validate_evidence`, `validate_evidence_count`                                                                                                                             | A piece of evidence and its cap.                                |
| `validate_config`, `validate_dispute_config`, `validate_allowed_ledger_count`                                                                                              | What a controller may configure.                                |
| `decided_outcome`, `validate_no_pending_payout`, `pending_tip_claimer`                                                                                                     | Which outcome a deal can no longer leave, and what that allows. |
| `tally_signatures`, `SignatureTally`, `apply_expiry_policy`                                                                                                                | Which outcome two signatures give, before and at expiry.        |
| `is_fee_collectable`                                                                                                                                                       | Whether what a deal left behind belongs to the operator.        |

### Everything else

| Item                                                                                | Where                                      | What it does                                                   |
| ----------------------------------------------------------------------------------- | ------------------------------------------ | -------------------------------------------------------------- |
| `caller_is_not_anonymous`, `caller_is_controller`                                   | `guards.rs`                                | The two endpoint guards.                                       |
| `deal_account`, `treasury_account`, `derive_deal_subaccount`, `treasury_subaccount` | `subaccounts.rs`                           | The accounts the canister owns.                                |
| `Account::of`                                                                       | `types/ledger_types.rs`                    | The default account of a principal.                            |
| `Page`                                                                              | `api/mod.rs`                               | The page a list endpoint returns.                              |
| `candid_result!`                                                                    | `api/mod.rs`                               | The named result of an endpoint.                               |
| `DealFees::arbitration_fee`, `DealFees::dispute_costs`                              | `types/deal.rs`                            | What a dispute costs a deal.                                   |
| `compute_arbitration_fee`, `split_unused_reserve`                                   | `services/disputes/fees.rs`                | The arithmetic of the panel fee.                               |
| `eligible_arbitrators`, `random_numbers`, `select_panel`                            | `services/disputes/panel.rs`               | Draw a panel.                                                  |
| `tally_votes`                                                                       | `services/disputes/voting.rs`              | Count its votes.                                               |
| `resolve`                                                                           | `services/disputes/payout.rs`              | Pay everyone an outcome entitles, and close the dispute.       |
| `execute_accept`, `execute_refund`                                                  | `services/deals/payout.rs`                 | Pay out a funded deal without a panel.                         |
| `resolve_expired`, `dispatch_tally`                                                 | `services/deals/`                          | End a deal by its signatures, at expiry or when a party signs. |
| `compute_deal_fees`, `Config::fees_for`                                             | `services/deals/fees.rs`, `types/state.rs` | The fee snapshot of a deal.                                    |
| `finish_pending_payout`                                                             | `services/deals/payout.rs`                 | Pays the outcome of a decided deal.                            |
| `ReliabilityScore`, `compute`                                                       | `services/reliability.rs`                  | A principal's score.                                           |

## Types and constants

| Item                                                                                                | Where                     | Use                                                       |
| --------------------------------------------------------------------------------------------------- | ------------------------- | --------------------------------------------------------- |
| `EscrowError`                                                                                       | `api/deals/errors.rs`     | The only error type.                                      |
| `Asset`                                                                                             | `types/asset.rs`          | The currency of a deal. Read the ledger with `as_icrc()`. |
| `Account`, `TransferLeg`, `PendingTransfer`                                                         | `types/ledger_types.rs`   | Ledger accounts, and which transfer of a deal is which.   |
| `Deal`, `Party`, `Deal::party`, `DealStatus::is_open`, `DealFees`, `TokenSnapshot`, `PendingPayout` | `types/deal.rs`           | The stored deal and its parts.                            |
| `Dispute::results_disclosed`, `DisputeConfig`, `PANEL_SIZE_CEILING`                                 | `types/dispute.rs`        | The stored dispute and its configuration.                 |
| `Config`, `DEFAULT_LEDGERS`                                                                         | `types/state.rs`          | The configuration of the canister and its defaults.       |
| `Value`, `token_owner`, `token_holder`                                                              | `types/icrc7.rs`          | ICRC-7 metadata and ownership.                            |
| `DisputeView::for_viewer`                                                                           | `api/disputes/results.rs` | The only way to show a dispute: it hides other votes.     |

Limits sit next to the code that enforces them: `MAX_*` in `validation.rs`, `MAX_EXPIRED_BATCH` in
`services/expiry.rs`, `MAX_FEE_COLLECTION_BATCH` in `services/admin.rs`, the reliability thresholds in
`services/reliability.rs`.

## Test helpers

In [`src/escrow/tests/it/utils/`](../../src/escrow/tests/it/utils/).

| Item                                                                                                | Path              | What it does                                               |
| --------------------------------------------------------------------------------------------------- | ----------------- | ---------------------------------------------------------- |
| `escrow_alone`, `escrow_and_ledger`, `tip_args`, `bound_deal_args`, `get_deal`, the test principals | `setup.rs`        | What most tests start from.                                |
| `Deal::sample`                                                                                      | `types/deal.rs`   | The deal unit tests start from.                            |
| `PicCanisterBuilder`                                                                                | `pic_canister.rs` | Installs a cargo-built wasm on PocketIC.                   |
| `PicCanisterTrait::update`, `query`                                                                 | `pic_canister.rs` | Typed calls.                                               |
| `PicCanister::upgrade`                                                                              | `pic_canister.rs` | Upgrades to the wasm of the last build.                    |
| `IcrcLedgerBuilder`                                                                                 | `icrc_ledger.rs`  | Installs the real ledger: fee, decimals, balances, subnet. |
| `IcrcLedger::allow_in`, `approve`, `transfer`, `balance_of*`                                        | `icrc_ledger.rs`  | The everyday ledger calls.                                 |
| `IcrcLedger::set_transfer_fee`, `change_transfer_fee`, `stop`, `last_transfer`                      | `icrc_ledger.rs`  | Makes a ledger misbehave, reads what it recorded.          |
| `PicCanister::submit`, `PicCanister::reply`, `tick_until`                                           | `pic_canister.rs` | Runs a call round by round, to act in the middle of it.    |
| `leave_unanswered`, `land_as_escrow`                                                                | `unanswered.rs`   | Loses the reply of a transfer, then lands it.              |

## Scripts

Listed in [`AGENTS.md`](../../AGENTS.md#commands) and [`structure.md`](structure.md#scripts).
