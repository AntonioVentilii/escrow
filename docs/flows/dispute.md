# Dispute flow

A dispute opens on a `Funded` bound deal: manually via `open_dispute`, automatically when a sign-tally produces a mixed outcome, or automatically when the deal's expiry policy produces a mixed tally on an expired deal (by default a missing signature counts as `Yes`, so one `No` against silence is mixed). A randomly-weighted panel of curated arbitrators votes; majority decides the outcome. Either party can also resolve out-of-band via matched `withdraw_dispute` proposals.

## How a dispute opens

```mermaid
flowchart LR
    F[Funded deal] --> Q{How?}
    Q -->|direct call by P or R| C[open_dispute]
    Q -->|sign mismatch pre-expiry| D[sign_yes × sign_no = Mixed<br/>→ services::deals::sign auto-opens]
    Q -->|expiry sweep, Mixed after the expiry policy| X[expiry → open<br/>opener = the party whose effective signature is No]
    C --> R[Disputed<br/>opener's signature stamped to No if Empty]
    D --> R
    X --> R
```

## Lifecycle (panel-resolved)

```mermaid
sequenceDiagram
    autonumber
    participant D as Disputer (P or R)
    participant E as Escrow
    participant Panel as Arbitrator panel (N members, raw_rand-weighted)
    participant CP as Counterparty
    participant L as ICRC Ledger

    D->>E: open_dispute(deal_id)
    E->>E: select N arbitrators (eligible × score-weighted, raw_rand)
    Note over E: Disputed: Evidence phase
    Note over E: opener's signature stamped to No if Empty

    %% --- Evidence window (default 3 days) ---
    par Both sides may submit evidence
        D->>E: submit_evidence({ note, artefact_url, sha256 })
    and
        CP->>E: submit_evidence(...)
    and
        Panel->>E: submit_evidence(...)
    end

    %% --- Voting window (default 2 days, opens at evidence_deadline) ---
    Panel->>E: cast_vote(ConcludedCorrectly | IncorrectlyConcluded | Abstain)
    Note over E: Voting (latest-wins per arbitrator)

    %% --- Finalize: a party or a panel member after the voting deadline; sweep does it automatically ---
    Note over E: voting_deadline_ns reached
    E->>E: tally_votes (quorum = floor(N/2)+1 non-abstain)

    alt Majority CC
        E->>L: split the reserves (DC) across non-abstain voters
        E->>L: transfer(unused reserve / 2 → P)
        E->>L: transfer(amount + unused reserve / 2 → R)
        Note over E: ArbitratedSettled
    else Majority IC
        E->>L: split the reserves (DC) across non-abstain voters
        E->>L: transfer(unused reserve / 2 → R)
        E->>L: transfer(amount + unused reserve / 2 → P)
        Note over E: ArbitratedRefunded
    else No majority (too few votes, or a tie)
        E->>E: replace each silent / abstaining arbitrator with a new draw (votes cast stay)
        Note over E: Voting again, deadline + voting window, no funds move
    end
```

## Out-of-band withdrawal

Both parties can independently propose an outcome during the Evidence phase. When both proposals match, the dispute resolves immediately and the panel receives a reduced fee (`withdraw_fee_pct`, default 25%) for the work already done.

```mermaid
sequenceDiagram
    autonumber
    participant P as Payer
    participant E as Escrow
    participant R as Recipient
    participant L as ICRC Ledger

    Note over E: Disputed (Evidence phase only)

    P->>E: withdraw_dispute({ proposal: Some(ConcludedCorrectly) })
    Note over E: payer_withdraw_proposal recorded
    R->>E: withdraw_dispute({ proposal: Some(ConcludedCorrectly) })
    Note over E: both proposals match → resolve

    E->>L: split (arbitration_fee × withdraw_fee_pct / 100) across panel
    E->>L: transfer(unused reserve / 2 → P)
    E->>L: transfer(amount + unused reserve / 2 → R) [matches CC outcome]
    Note over E: ArbitratedSettled (Withdrawn)
```

`withdraw_dispute({ proposal: None })` retracts a prior proposal. Mismatched proposals stay recorded silently, either side can amend until both align.

Once the proposals match, the agreement is final. If its payouts fail (the ledger is down), a new `withdraw_dispute` from either party, `finalize_dispute` or the housekeeping sweep finishes them, also after the evidence window.

## Status path

```mermaid
stateDiagram-v2
    Funded --> Disputed: open_dispute / Mixed sign-tally / expiry Mixed
    Disputed --> ArbitratedSettled: majority CC OR Withdrawn(CC)
    Disputed --> ArbitratedRefunded: majority IC OR Withdrawn(IC)
    Disputed --> Disputed: no majority, silent arbitrators replaced, new voting round
```

## Endpoints

| Step                  | Endpoint                                                                                                                                               |
| --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Open (manual)         | `open_dispute(deal_id)`: records a `No` for the caller, if it had not signed                                                                           |
| Submit evidence       | `submit_evidence({ note?, artefact_url?, artefact_sha256? })` (party or panel member, up to `MAX_EVIDENCE_PER_SUBMITTER` each, else `TooMuchEvidence`) |
| Vote (panel only)     | `cast_vote({ vote })` during the voting window; latest-wins                                                                                            |
| Force-finalize        | `finalize_dispute(dispute_id)`: a party or panel member after `voting_deadline_ns`; sweep auto-runs                                                    |
| Out-of-band agreement | `withdraw_dispute({ proposal: Some(vote) \| None })`, Evidence phase only                                                                              |
| Public read           | `get_public_dispute(dispute_id)`: no party / panel principals, no evidence URLs                                                                        |

## Notes

- **Tip flows can't be disputed**, no bound counterparty. Returns `DisputeRequiresBoundRecipient`.
- **Per-deal panel size** can be locked at `create_deal` time via `panel_size: Some(n)`, bounded by `[DisputeConfig.min_panel_size, DisputeConfig.max_panel_size]`. The locked value survives subsequent `update_config` changes.
- **Waiting for arbitrators**: when a deal reaches expiry with a mixed tally and too few eligible arbitrators (active, the two parties excluded) to fill its panel, the deal stays `Funded` with its funds and `awaiting_arbitrators_since_ns` records the first attempt. The expiry sweep tries again on every round with the deal's panel size (its locked `panel_size`, or the canister default at that attempt when it has none), and opens the dispute as soon as enough arbitrators are registered, which clears the field. A party opening a dispute before expiry gets `InsufficientArbitrators` and can retry.
- **Arbitrators must vote**: a round without a majority (too few votes, or a tie) decides nothing and moves no funds. Each arbitrator who did not vote or abstained is replaced by one drawn at random from the eligible pool, leaving out everyone who has already sat on this panel; the votes cast stay, and the panel votes again for one more voting window. The replaced arbitrators are listed in `replaced_arbitrators`. When nobody is left to draw, the silent ones keep their seat for the new round; the dispute stays open until a majority decides it.
- **Votes stay hidden until resolution**: while the dispute is not `Resolved`, every reply that carries a `DisputeView` (`get_dispute`, `list_my_disputes`, and the replies of `open_dispute`, `submit_evidence`, `cast_vote`, `finalize_dispute`, `withdraw_dispute`) shows each arbitrator only their own vote, and the parties no vote at all: the other `panel[i].vote` come back as `None`. Who sits on the panel stays visible. This holds across voting rounds. Once `Resolved`, everyone allowed to see the dispute sees every vote. The score rewards voting with the majority, so seeing the early votes would push late voters to follow them ([#88](https://github.com/AntonioVentilii/escrow/issues/88)). Storage is unchanged: a controller reading stable memory could still see them.
- **Reliability scoring**: arbitrators in the majority on a CC/IC outcome get `+1 disputes_voted` and `+1 disputes_with_majority`; those who voted against it only `+1 disputes_voted`, which lowers their score. Replaced arbitrators and `Withdrawn` outcomes only bump `disputes_assigned`.
- **Retried payouts**: the panel transfers are not atomic, so each paid seat records `paid_at_ns`, `payout_tx` and the ledger fee the transfer cost (`payout_ledger_fee`). A finalize or withdrawal that stopped partway pays only the seats still unpaid, and the prevailing payout deducts the fees the panel transfers actually cost, so a ledger fee that changed between the attempts still leaves the subaccount with at most rounding dust ([#101](https://github.com/AntonioVentilii/escrow/issues/101)). A panel transfer that landed but whose reply was lost is resent exactly and the ledger answers `Duplicate`; the seat then records the fee read for the first attempt, which is what that transfer paid, not the fee read for the retry. The prevailing payout never asks for more than the deal subaccount holds less its own ledger fee, so even a wrong recorded fee cannot leave the dispute unable to close ([#135](https://github.com/AntonioVentilii/escrow/issues/135)).
- **Auto-finalize timer** runs every 5 minutes; per-dispute errors are swallowed so a single ledger blip doesn't block the whole sweep.
- **Design history**: see [RFC-001](../rfcs/0001-dispute-resolution.md) for the dispute-resolution design rationale.
