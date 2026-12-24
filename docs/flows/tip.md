# Tip flow

Payer locks tokens for an unknown recipient. Anyone with the bearer claim code can claim before expiry; otherwise the funds refund to the payer.

The payer's deposit lands in the deal subaccount **at create time** (commit-at-first-action). There is no separate `fund_deal` step.

## Sequence

```mermaid
sequenceDiagram
    autonumber
    participant P as Payer
    participant E as Escrow
    participant L as ICRC Ledger
    participant R as Recipient (anyone with code)

    P->>L: icrc2_approve(E, amount + LF)
    P->>E: create_deal({ recipient: None, amount, expiry })
    Note over E: generate claim_code (raw_rand)
    E->>L: transfer_from(P → escrow subaccount, amount)
    E-->>P: deal_id + claim_code (in DealView)
    Note over E: Funded, no counterparty consent needed for tips

    Note over P,R: Payer shares QR / link (deal_id + claim_code)

    R->>E: accept_deal(deal_id, claim_code)
    E->>L: transfer(escrow → R, amount − EF − LF)
    Note over E: payout landed: bind R as recipient, recipient_consent = Accepted, Settled
```

## Status path

```mermaid
stateDiagram-v2
    [*] --> Funded: create_deal (pulls amount atomically)
    Funded --> Settled: accept_deal(claim_code)
    Funded --> Refunded: expiry sweep OR manual reclaim_deal(P)
```

Tips skip `Created` entirely: the payer's deposit is the only obligation, and it happens inside `create_deal`. Status goes straight to `Funded`.

## Endpoints

| Step                   | Endpoint                                                                                                                                                |
| ---------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Create + fund (atomic) | `create_deal({ recipient: None, … })`                                                                                                                   |
| Claim                  | `accept_deal(deal_id, claim_code)`                                                                                                                      |
| Refund (manual)        | `reclaim_deal(deal_id)` (payer only, after expiry)                                                                                                      |
| Refund (auto)          | `process_expired_deals(limit)` (or 5-min housekeeping)                                                                                                  |
| Preview for QR         | `get_claimable_deal(deal_id, claim_code)` (the code from the link; hides it in the reply; the caller must be signed in, a temporary identity is enough) |

## Notes

- **No `creation_fee`.** Tips have no bound counterparty to spam, so no anti-spam deterrent applies.
- **No signature tally.** `sign_yes` / `sign_no` reject tip deals with `DisputeRequiresBoundRecipient`.
- **Disputes unavailable.** Same reason, no bound counterparty in canister state.
- **Expiry = refund payer.** A tip has no signatures, so an unclaimed tip always goes back to the payer. Bound deals instead follow their `expiry_policy`: by default (`ReleaseToRecipient`) silence releases to the recipient.
- **A failed claim leaves the tip a tip.** The claimer becomes the recipient only in the write that stores the landed payout. If the ledger refuses the payout, nothing moved and the tip is unclaimed again: anyone with the code may claim it, and at expiry it refunds the payer.
- **A claim whose payout went unanswered belongs to its claimer.** The payout is recorded on the deal (`pending_transfer`) before it is sent and may have landed. Until its outcome is known, another caller with the code gets `RecipientMismatch`; the claimer's next `accept_deal` (even after expiry), `reclaim_deal` and the expiry sweep resend that same payout to the claimer instead of refunding, and the ledger answers `Duplicate` if it had landed.
- **Long-form guide:** [`TIPS.md`](../../TIPS.md) covers the bearer-token security model, node-provider visibility caveats, and frontend integration.
