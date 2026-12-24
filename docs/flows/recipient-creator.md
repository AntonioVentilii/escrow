# Recipient-creator deal (3b: invoice)

Recipient creates the deal with the payer specified: their `DC/2` reserve and the `creation_fee` are pulled atomically inside `create_deal`. Payer's `consent_deal` then **deposits `amount + DC/2`** (the payer's first money-moving action) and auto-flips status to `Funded`. Both parties sign at settlement time.

There is no separate `fund_deal` step.

## Sequence

```mermaid
sequenceDiagram
    autonumber
    participant R as Recipient (creator)
    participant E as Escrow
    participant L as ICRC Ledger
    participant T as Treasury subaccount
    participant P as Payer

    %% --- Pre-approve + create (deposits DC/2 + creation_fee atomically) ---
    R->>L: icrc2_approve(E, DC/2 + creation_fee + 2*LF)
    R->>E: create_deal({ payer: P, recipient: R, amount, expiry })
    E->>L: transfer_from(R → escrow subaccount, DC/2)
    E->>L: transfer_from(R → treasury subaccount, creation_fee)
    Note over T: treasury += creation_fee (forfeited, never refunded)
    E-->>R: deal_id (R consent = Accepted, P consent = Pending)
    Note over E: Created: recipient has deposited everything they owe

    %% --- Payer consent (deposits amount + DC/2 + auto-flips to Funded) ---
    P->>L: icrc2_approve(E, amount + DC/2 + LF)
    P->>E: consent_deal(deal_id)
    E->>L: transfer_from(P → escrow subaccount, amount + DC/2)
    Note over E: both consents Accepted → status auto-flips to Funded

    %% --- Two-signature tally (happy path: both Yes) ---
    P->>E: sign_yes(deal_id)
    Note over E: payer_signature = Yes, tally Pending → stays Funded
    R->>E: sign_yes(deal_id)
    Note over E: BothYes tally → settle
    Note over E: (R can also call accept_deal: routes to sign_yes for bound deals)
    E->>L: transfer(escrow → R, amount − EF + DC/2 − LF)
    E->>L: transfer(escrow → P, DC/2 − LF)
    Note over E: Settled
```

## Status path

Same as [payer-creator](./payer-creator.md#status-path): the post-`Funded` state machine is shared. The only difference is the path _into_ `Created`:

- **3a** → payer creates and deposits `amount + DC/2` at create.
- **3b** → recipient creates and deposits `DC/2` at create; payer deposits `amount + DC/2` at consent.

Both flows reach `Funded` once both consents are `Accepted` (which only happens after the counterparty's money-moving consent).

## Endpoints

| Step                              | Endpoint                                                                                   |
| --------------------------------- | ------------------------------------------------------------------------------------------ |
| Approve + create (atomic deposit) | `create_deal({ payer: Some(P), recipient: Some(R), … })` (pulls `DC/2 + creation_fee`)     |
| Payer consent + deposit           | `consent_deal(deal_id)` (pulls `amount + DC/2`; auto-flips to Funded)                      |
| Sign Yes                          | `sign_yes(deal_id)` (or `accept_deal` for the recipient)                                   |
| Sign No                           | `sign_no(deal_id)`                                                                         |
| Open dispute manually             | `open_dispute(deal_id)`                                                                    |
| Reclaim after expiry (P only)     | `reclaim_deal(deal_id)`: routes through the same expiry dispatch (`expiry_policy` + tally) |

## Failure mode at create time

If the recipient hasn't approved the canister to pull `DC/2 + creation_fee` before calling `create_deal`, the call fails. The error variant depends on which transfer failed: `EscrowError::DisputeReserveRequired` if the big deposit failed first, `EscrowError::CreationFeeRequired` if the big deposit succeeded but the treasury transfer failed (in which case the big deposit is refunded back). If the ledger refused the big deposit no money has moved and no deal is stored, so failed calls cannot grow the canister state; if the outcome is uncertain (the call was rejected or its reply could not be read) the deal is kept as `Cancelled` instead, so its subaccount stays on record. If the treasury transfer failed, the half-formed deal is rolled forward to `Cancelled` and the big deposit is refunded, keeping a record of the money that moved. If that refund fails too (for example the ledger is unavailable), the deal records the deposit, which stays in the subaccount of the cancelled deal, and `cancel_deal` on it sends the creator back at most that recorded deposit minus one ledger fee; the same call recovers a deposit whose pull had an uncertain outcome. Either way no `Created` record stays behind and no deposit is lost.

One case is not covered: the canister itself stops halfway through the call, for example because it is upgraded without being stopped first. The deal then stays `Created` and says that the creator paid, whether or not the deposit arrived. Stop the canister before an upgrade, as the IC recommends.

```mermaid
sequenceDiagram
    autonumber
    participant R as Recipient
    participant E as Escrow
    participant L as ICRC Ledger

    R->>E: create_deal(...)
    Note over E: insert deal (Created)
    E->>L: transfer_from(R → escrow, DC/2)
    L-->>E: insufficient allowance
    E->>E: remove the deal
    E-->>R: Err(DisputeReserveRequired)
```

## Failure mode at consent time

If the payer hasn't approved enough to cover `amount + DC/2 + LF` before calling `consent_deal`, the transfer fails and the deal stays `Created` with `payer_consent = Pending` so the payer can fix the approval and retry.

## Tally outcomes + expiry behaviour

Identical to [payer-creator's tally + expiry tables](./payer-creator.md#tally-outcomes).
