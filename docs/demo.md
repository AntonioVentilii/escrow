# Local demo

[`scripts/demo.sh`](../scripts/demo.sh) runs the escrow end to end on a local replica and prints every balance as it moves. It needs no setup beyond the tools below and leaves nothing behind: the replica starts with `--clean` and stops at the end, and the throwaway identities live in a temporary `DFX_CONFIG_ROOT`.

```bash
scripts/demo.sh
```

It takes about two minutes, most of it waiting for the dispute windows, which the script shortens to 20 seconds each.

## What it shows

1. **A deal both parties sign Yes.** The payer creates a deal for a known recipient and deposits the amount plus its dispute reserve; the recipient accepts and deposits its own reserve. Both sign `Yes`: the recipient is paid and each reserve goes back to its owner.
2. **A deal the parties disagree on.** The recipient signs `Yes`, the payer signs `No`, so a dispute opens with three arbitrators drawn at random. The recipient submits evidence, the panel votes, and finalizing pays the panel from the two reserves and releases the amount to the recipient.
3. **A tip nobody claims.** The payer locks a tip behind a claim code with a 15-second expiry. Nobody claims it, so after the timeout the payer reclaims it.

Every step prints the deal status and the balances of the payer, the recipient and, for the dispute, each arbitrator. The amounts are in base units of a demo token with 8 decimals and a ledger fee of 10 000.

## Sample output

The balance lines are net changes since the start of each scenario, ledger fees and the escrow's service and creation fees included.

```text
== 1. A deal both parties sign Yes
   amount 1,000,000,000, ledger fee 10,000 per transfer or approval
   deal 1 created by the payer and accepted by the recipient: Funded
   recipient signs Yes: Funded
   payer signs Yes: Settled
   payer -1,000,060,000   recipient +999,950,000   (net change since before the deal)

== 2. A deal the parties disagree on
   payer -1,025,050,000   recipient -25,020,000   (deal 2 funded: amount and reserves deposited)
   recipient signs Yes, payer signs No: Disputed, dispute 1 opened with a random panel
   recipient submits evidence; waiting for the evidence window to close
   the three arbitrators vote that the deal concluded correctly; waiting for the voting window
   dispute finalized: ArbitratedSettled
   arbitrator arb1 +16,666,666
   arbitrator arb2 +16,666,666
   arbitrator arb3 +16,666,666
   payer -1,025,050,000   recipient +974,940,001   (net change since before the deal)

== 3. A tip nobody claims
   payer -1,000,020,000   recipient +0   (tip 3 locked for 15 seconds: Funded)
   after the timeout the payer reclaims it: Refunded
   payer -50,000   recipient +0   (net change since before the tip)
```

In the dispute each party's reserve (25,000,000, half of a 5% panel fee) pays the panel, and the recipient receives the full amount minus the ledger fees of the panel transfers and its own.

## Requirements

- [`dfx`](https://internetcomputer.org/docs/building-apps/getting-started/install).
- The Rust toolchain pinned in `rust-toolchain.toml` (with its `wasm32-unknown-unknown` target): the script builds the canister with `cargo`.
- `python3`, to read the ledger's Candid interface out of its wasm.
- `jq`, `curl`, `shasum`, `gunzip` and `realpath`.
- The project's local port free: the script refuses to run if a replica is already up for this project.

The ICRC ledger is the same pinned DFINITY release the integration suite uses. The script reads its version and SHA-256 from the test fixture (`src/escrow/tests/it/utils/icrc_ledger.rs`), reuses the copy the tests cached under `target/` and otherwise downloads and verifies it.

## Where to go next

- The flows behind each step, with diagrams: [`docs/flows/`](flows/).
- The same flows as assertions on exact balances: the integration suite (`npm run test:integration`).
