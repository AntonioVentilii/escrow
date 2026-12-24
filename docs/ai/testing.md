# Testing

## Where tests live

- **Unit tests** sit at the bottom of the module they test, in `#[cfg(test)] mod tests`,
  or in a `tests.rs` of its own when the module is over the line cap (`ledger/tests.rs`). They cover
  pure logic: validators, tallies, fee arithmetic, indexes, ledger replies. They cannot make
  inter-canister calls or read `ic_cdk::api::time()`.
- **Integration tests** sit in [`src/escrow/tests/it/`](../../src/escrow/tests/it/), one binary whose
  modules are declared in `main.rs`. They install the release wasm and a real ICRC ledger on PocketIC
  and call the canister through Candid. Everything that moves money is tested here, on the balances.

| Integration module                                                                              | What it covers                                             |
| ----------------------------------------------------------------------------------------------- | ---------------------------------------------------------- |
| `deals_money_flow`, `tips_money_flow`, `disputes_money_flow`                                    | Balances of every party through a whole flow.              |
| `ledger_dedup`                                                                                  | Lost replies, resends, `Duplicate`, `TooOld`, fee changes. |
| `tip_claim_retries`                                                                             | A tip claim without an answer: who is paid, and once.      |
| `disputes_open`, `disputes_evidence`, `disputes_vote`, `disputes_finalize`, `disputes_withdraw` | Refusals of each dispute endpoint.                         |
| `payout_under_way`                                                                              | An outcome that can no longer change.                      |
| `fee_rises`                                                                                     | A ledger fee that rises between a transfer and its retry.  |
| `small_deals`                                                                                   | Amounts close to the ledger fee.                           |
| `guards`                                                                                        | Who may call each endpoint of `escrow.did`.                |
| `housekeeping`                                                                                  | The expiry sweep called by hand.                           |
| `admin_config`, `admin_treasury`, `arbitrators`, `reliability`, `icrc7_metadata`                | Their endpoints.                                           |

## How a test is written

- Its name is a sentence that says the behaviour:
  `withdraw_retry_after_ledger_failure_keeps_the_recorded_agreement`. No `test_` prefix: clippy's
  `redundant_test_prefix` refuses it.
- Start from `escrow_and_ledger()` in `utils/setup.rs`, and from `tip_args` or `bound_deal_args` for
  a deal. A test with other needs builds its own with `PicCanisterBuilder` and `IcrcLedgerBuilder`. The
  other helpers are in [`reusability.md`](reusability.md#test-helpers).
- Call with `escrow.update(caller, "method", (args,))` or `.query(...)`, typed on the result. A guard
  that refuses the caller comes back as `Err(String)`.
- `unwrap()`, `expect()` and `panic!()` are fine in tests.

## What a state-changing flow needs

1. The whole flow, asserting on balances and on what is left in the deal subaccount.
2. The same call twice: the second changes nothing (rule 15).
3. One refusal per `EscrowError` variant the flow can return.
4. When it sends more than one transfer: a stop between two of them, then a retry. Put the ledger on
   another subnet (`IcrcLedgerBuilder::on_subnet`), because on one subnet all the transfers finish in the
   same round.
5. When a reply can be lost: the ledger on the NNS subnet and the helpers in `utils/unanswered.rs`, as in
   `ledger_dedup.rs`.

## Commands

```bash
npm run test               # unit tests
npm run build              # the integration tests load this wasm
npm run test:integration
```

- After a change to the canister, build again before the integration tests: they do not do it.
- The first run downloads the PocketIC server and the ICRC ledger. The ledger is checked against its
  SHA-256 and cached under `target/`. `POCKET_IC_BIN` points the tests to a server already on disk.
- One module or one test: `cargo test --test it ledger_dedup::`.
