# Escrow

An escrow engine for the [Internet Computer](https://internetcomputer.org/): a single Rust canister that holds ICRC tokens for two parties until they agree on how the deal ended, and calls in a randomly drawn panel of arbitrators when they don't.

**Who it is for.** Apps where people who don't know each other exchange value and part of the deal happens off-chain: a peer-to-peer trade paid by bank transfer, a freelance job, a second-hand sale, a tip sent as a link. The canister cannot see whether the goods arrived or the transfer landed, so the two parties tell it, and human arbitration takes over when they disagree.

**Why the Internet Computer.** The canister holds the funds itself, each deal in its own subaccount, and moves them with ICRC-1 / ICRC-2 calls: no bridge, no off-chain server, no keeper bot. On-chain timers handle expiry, the management canister's `raw_rand` draws the arbitrator panels, and any token whose ledger implements ICRC-1 and ICRC-2 works (deposits use `icrc2_transfer_from`), including chain-key tokens such as ckBTC, ckETH and ckUSDC.

> [!WARNING]
> Pre-1.0 and not audited. The staging canister can be reinstalled at any time, which wipes its deals. Do not use it with funds you cannot afford to lose. See [What is not there yet](#what-is-not-there-yet).

## How a deal works

1. **Create.** One party creates the deal and, in the same call, deposits what it owes: a small dispute reserve, plus the amount if the creator is the payer. A recipient can also create the deal as an invoice and deposit only its reserve.
2. **Consent.** The other party accepts and deposits its own share: its reserve, plus the amount if it is the payer. The deal is now `Funded`.
3. **Sign.** Each party signs `Yes` (the deal went through) or `No` (it did not).
4. **Outcome.** Both `Yes`: the recipient is paid. Both `No`: the payer is refunded. One of each: a dispute opens.
5. **Dispute.** A panel drawn at random from a curated pool of arbitrators reviews the evidence and votes; the majority decides. Arbitrators can only release the funds to the recipient or refund the payer, never send them anywhere else.
6. **Timeout.** When a funded deal expires, a timer resolves it with the rule of step 4. What a party that never signed counts as is chosen by the creator and shown to the other party before it accepts: `Yes` by default, so a silent deal settles to the recipient and a payer who did not get what was promised must sign `No` before the deadline; or `No`, so silence refunds the payer; or a dispute.

```mermaid
stateDiagram-v2
    [*] --> Created: create_deal
    Created --> Funded: consent_deal
    Created --> Cancelled: cancel_deal
    Created --> Rejected: reject_deal
    Funded --> Settled: both sign Yes
    Funded --> Aborted: both sign No
    Funded --> Disputed: one Yes, one No
    Disputed --> ArbitratedSettled: panel releases
    Disputed --> ArbitratedRefunded: panel refunds
```

**Tips** are the one-sided variant: the payer locks funds behind a random claim code, whoever holds the code can claim them, and an unclaimed tip goes back to the payer after expiry.

The escrow's own fees (service fee, creation fee, dispute reserve) are fixed per deal when it is created, so a later configuration change cannot alter a deal in flight; the token ledger's transfer fee is charged at its current value on each transfer. Every deal is also an [ICRC-7](https://github.com/dfinity/ICRC/tree/main/ICRCs/ICRC-7) NFT, so wallets and explorers can list deals without custom code.

## Try it

The integration suite installs the canister and a real ICRC ledger in [PocketIC](https://github.com/dfinity/pocketic), drives the deal flows end to end and checks the resulting balances:

```bash
npm run build
npm run test:integration
```

It needs npm and the Rust toolchain pinned in `rust-toolchain.toml`. The ledger wasm is downloaded once from a pinned DFINITY release and checked against its SHA-256.

To watch the same flows happen on a local replica, with every balance printed as it moves, run the [local demo](docs/demo.md) (`scripts/demo.sh`, about two minutes).

The flows are also drawn, with sequence and state diagrams, in [`docs/flows/`](docs/flows/):

| Flow                                                          | What happens                                                                   |
| ------------------------------------------------------------- | ------------------------------------------------------------------------------ |
| [Payer creates the deal](docs/flows/payer-creator.md)         | The payer locks the amount and invites a known recipient.                      |
| [Recipient creates the deal](docs/flows/recipient-creator.md) | The recipient sends an invoice; the payer funds it by accepting.               |
| [Dispute](docs/flows/dispute.md)                              | Evidence, panel vote, payout, or an out-of-band agreement between the parties. |
| [Tip](docs/flows/tip.md)                                      | Funds locked behind a claim code for anyone who has the link.                  |

## What is not there yet

| Area        | Today                                                                           | Next                                                                                                         |
| ----------- | ------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------ |
| Control     | The canister's controllers can upgrade it, so they could move any deal's funds. | Governance where no single party can upgrade or move funds alone. Not started.                               |
| Arbitrators | Registered by the controllers.                                                  | Open registration with stake.                                                                                |
| Settlement  | ICRC tokens only, chain-key tokens included.                                    | Native settlement on other chains through threshold signatures. Not started; `Asset` is the extension point. |
| Evidence    | A note, a URL and the SHA-256 of the file.                                      | Verifiable proofs of an off-chain payment.                                                                   |
| Storage     | In `ic-stable-structures`. Closed deals are never pruned, so it keeps growing.  | Archiving concluded deals, see [scalability](src/escrow/README.md#scalability--limitations).                 |
| Audit       | None.                                                                           | Before any 1.0.                                                                                              |

## Documentation

- [`src/escrow/README.md`](src/escrow/README.md): the full API, the deal lifecycle, fee accounting and the ICRC-7 interface.
- [`TIPS.md`](TIPS.md): the tip flow's security model and frontend notes.
- [`docs/rfcs/`](docs/rfcs/): design decisions, including [dispute resolution](docs/rfcs/0001-dispute-resolution.md) and [fees and reserves](docs/rfcs/0002-symmetric-escrow-fees.md).

Standards implemented: ICRC-1 and ICRC-2 (token transfers and approvals, through the token's ledger), ICRC-7 (deals as NFTs) and ICRC-10 (supported-standards discovery).

## Project guidelines and AI agent docs

This project follows strict development patterns. AI agents (Claude Code, Cursor, Copilot, Codex, …) and humans should start at the canonical entry point:

- **[AGENTS.md](./AGENTS.md)**: universal entry for every AI agent.
- **[CLAUDE.md](./CLAUDE.md)**: Claude-specific runtime layer (defers to AGENTS.md).
- **[docs/ai/](./docs/ai/)**: long-form documentation:
  - [`docs/ai/governance.md`](./docs/ai/governance.md): truth hierarchy, boundaries, capabilities, RFC workflow, meta-update rule.
  - [`docs/ai/pr-and-ci.md`](./docs/ai/pr-and-ci.md): PR conventions, CI gates, local quality gates.
  - [`docs/ai/backend/`](./docs/ai/backend/): Rust + IC + ICRC + state-machine + Candid conventions, structure, patterns.
- **[docs/rfcs/](./docs/rfcs/)**: substantive design RFCs.
- **[.agents/workflows/](./.agents/workflows/)**: operational runbooks (deploy, …).
- **[.claude/rules/](./.claude/rules/)**: Claude-only quick-reference cards that defer to `docs/ai/`.
