> **Looking for the visual flow?** [`docs/flows/tip.md`](docs/flows/tip.md) has a compact sequence + state diagram for tips. The full set of flows (tip / payer-creator / recipient-creator / dispute) lives under [`docs/flows/`](docs/flows/). This file keeps the long-form security model + frontend integration notes for the tip flow specifically.

## Tip flow (MVP)

The tip flow is a simple **YES/YES escrow flow** under the canister's commit-at-first-action principle: the payer's `create_deal` ALSO funds the deal in one shot (no separate `fund_deal` step). The shape:

- the payer pre-approves the canister for `amount + LF`, then calls `create_deal({ recipient: None, amount, expires_at_ns })`: the canister pulls the funds and the deal goes straight to `Funded`
- the recipient receives a QR code or link containing the `deal_id` and `claim_code`
- if the recipient signs up, provides the correct claim code, and accepts before expiry, the funds are released
- if the recipient never claims the tip, the funds are refunded after the deadline

### Claim code

Every deal gets a **cryptographically random 128-bit claim code** (generated via `raw_rand`). For open (unbound-recipient) deals, this code must be provided in `accept_deal` to authorize the fund release. The claim code is:

- Returned to the creator in the `DealView` after `create_deal`
- **Never** exposed via `get_claimable_deal` (the preview, for any signed-in caller with the code)
- Encoded in the QR code / share link alongside the `deal_id`
- Not required when the recipient's principal is already bound to the deal

### Consent

For tips, consent is handled implicitly:

- **Payer consent** → automatically `Accepted` at creation (the payer initiated the tip)
- **Recipient consent** → automatically `Accepted` when the recipient claims (`accept_deal`), in the same write that binds the claimer as recipient once the payout landed

For two-party deals where both parties are known upfront, the creator consents by creating the deal and the other party with `consent_deal`, which also deposits its share.

### Expiry & Refund Mechanism

Refunds after expiry are handled in two complementary ways:

- **Automatic refund (cron timer)**
  - the escrow canister runs a repeating timer (every 5 minutes) that finds expired tips nobody claimed and refunds them: no user interaction needed. A claim whose payout is still unanswered is paid to its claimer instead
  - the timer is started on canister install (`#[init]`) and restarted on every upgrade (`#[post_upgrade]`)
  - a re-entrancy guard ensures at most one sweep is in-flight at a time

- **Manual reclaim (fallback)**
  - the payer can always explicitly call `reclaim_deal(deal_id)` after expiry
  - useful as a fallback if a specific deal was missed by the sweep batch limit

> [!WARNING]
> All funding, settlement, and refund operations **must be idempotent**.
> This prevents double execution in case of retries, race conditions, or partial failures.

---

# Sequence Diagram (idiomatic)

```mermaid
sequenceDiagram
    participant P as Payer (User A)
    participant F as Frontend (OISY)
    participant E as Escrow Canister
    participant L as Token Ledger (ICRC)
    participant R as Recipient (User B)

    %% --- CREATE DEAL (commit-at-first-action: pulls funds atomically) ---
    P->>L: approve(E, amount + LF)
    P->>F: Start tip flow
    F->>E: create_deal(amount, expiry, recipient = None)
    E->>E: generate claim_code via raw_rand
    E->>L: transfer_from(P -> escrow_subaccount, amount)
    E-->>F: deal_id + escrow_subaccount + claim_code, status = FUNDED

    %% --- SHARE ---
    F->>P: Show QR / link (deal_id + claim_code)

    %% --- CLAIM ---
    R->>F: Open QR / link
    Note over F,E: No endpoint for deals answers an anonymous caller.<br/>Before the login, a temporary identity made by the frontend can read the preview.
    F->>E: get_claimable_deal(deal_id, claim_code)
    F->>R: Show tip preview, prompt login / signup

    Note over R,E: The claim pays the caller, so it goes out with the identity of the login.
    R->>F: accept_deal(deal_id, claim_code)
    F->>E: accept_deal(deal_id, claim_code)

    %% --- SETTLEMENT ---
    E->>L: transfer(escrow_subaccount -> R)

    %% --- BIND RECIPIENT (only once the payout landed) ---
    E->>E: bind R as recipient, set recipient_consent = Accepted
    E-->>F: status = SETTLED

    %% --- EXPIRY PATH ---
    alt Not claimed before expiry
        opt Automatic (cron timer)
            E->>E: detect expired deal (every 5 min)
        end
        opt Manual reclaim (fallback)
            P->>F: Ask for the refund
            F->>E: reclaim_deal(deal_id)
        end
        E->>L: transfer(escrow_subaccount -> P)
        E-->>F: status = REFUNDED
    end
```

---

# Other flows

The two-party deal and dispute flows used to live here as standalone Mermaid diagrams. They've moved into the dedicated visual-flow docs so they stay in sync with the canister behaviour:

- [`docs/flows/payer-creator.md`](docs/flows/payer-creator.md): payer creates a bound deal with a known recipient (former "Two-party deal flow").
- [`docs/flows/recipient-creator.md`](docs/flows/recipient-creator.md): recipient creates an invoice for a known payer (atomic dispute reserve at create time).
- [`docs/flows/dispute.md`](docs/flows/dispute.md): open / evidence / vote / finalize / out-of-band withdraw.

The **post-funding** behaviour for bound deals is no longer "recipient unilaterally calls `accept_deal` and the deal settles". It's now a two-party signature tally: each side calls `sign_yes` / `sign_no` and the outcome is decided by the combined result (both `Yes` → `Settled`, both `No` → `Aborted`, mixed → auto-`Disputed`). At expiry, any `Empty` signature defaults to `Yes` (silence = release), unless the deal chose another `expiry_policy` at creation (`RefundToPayer`: silence counts as `No`; `OpenDispute`: silence opens a dispute). See the visual flows for the diagrams.
