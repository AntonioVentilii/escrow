# Payer-creator deal (3a)

Payer creates a bound deal with a known recipient and **deposits everything they owe at create time**: `amount + DC/2` to the deal subaccount and `creation_fee` to the canister-owned treasury subaccount. Recipient consents (which deposits _their_ `DC/2` and auto-flips status to `Funded`). Both parties then sign at settlement time.

There is no separate `fund_deal` step.

## Sequence

```mermaid
sequenceDiagram
    autonumber
    participant P as Payer (creator)
    participant E as Escrow
    participant L as ICRC Ledger
    participant T as Treasury subaccount
    participant R as Recipient

    %% --- Create (commit-at-first-action) ---
    P->>L: icrc2_approve(E, amount + DC/2 + creation_fee + 2*LF)
    P->>E: create_deal({ payer: P, recipient: R, amount, expiry })
    E->>L: transfer_from(P → escrow subaccount, amount + DC/2)
    E->>L: transfer_from(P → treasury subaccount, creation_fee)
    Note over T: treasury += creation_fee (forfeited, never refunded)
    E-->>P: deal_id (P consent = Accepted, R consent = Pending)
    Note over E: Created: payer has deposited everything they owe

    %% --- Recipient consent (deposits DC/2 + auto-flips to Funded) ---
    R->>L: icrc2_approve(E, DC/2 + LF)
    R->>E: consent_deal(deal_id)
    E->>L: transfer_from(R → escrow subaccount, DC/2)
    Note over E: both consents Accepted → status auto-flips to Funded

    %% --- Two-signature tally (happy path: both Yes) ---
    R->>E: sign_yes(deal_id)
    Note over E: recipient_signature = Yes, tally Pending → stays Funded
    Note over E: (R can also call accept_deal: routes to sign_yes for bound deals)
    P->>E: sign_yes(deal_id)
    Note over E: BothYes tally → settle
    E->>L: transfer(escrow → R, amount − EF + DC/2 − LF)
    E->>L: transfer(escrow → P, DC/2 − LF)
    Note over E: Settled
```

## Status path

```mermaid
stateDiagram-v2
    [*] --> Created: create_deal (P deposits amount + DC/2 + creation_fee)
    Created --> Cancelled: cancel_deal (either)
    Created --> Rejected: reject_deal (either)
    Created --> Funded: consent_deal (R deposits DC/2 → both Accepted)
    Funded --> Settled: BothYes tally
    Funded --> Aborted: BothNo tally
    Funded --> Disputed: Mixed tally (auto-open) OR explicit open_dispute
    Funded --> Settled: expiry under ReleaseToRecipient (default), nobody signed No
    Funded --> Aborted: expiry under RefundToPayer, nobody signed Yes
    Funded --> Disputed: expiry with a signed vote against the policy, or any silence under OpenDispute
```

Note that `Funded` is now reached **at consent time** for bound deals (when the counterparty deposits and both consents are Accepted), not at a separate `fund_deal` step.

## Endpoints

| Step                          | Endpoint                                                                                   |
| ----------------------------- | ------------------------------------------------------------------------------------------ |
| Create + payer deposit        | `create_deal({ recipient: Some(R), … })` (pulls `amount + DC/2 + creation_fee` via ICRC-2) |
| Recipient consent + reserve   | `consent_deal(deal_id)` (pulls `DC/2` via ICRC-2; auto-flips to Funded)                    |
| Sign Yes                      | `sign_yes(deal_id)` (or `accept_deal` for the recipient)                                   |
| Sign No                       | `sign_no(deal_id)`                                                                         |
| Open dispute manually         | `open_dispute(deal_id)`                                                                    |
| Reclaim after expiry (P only) | `reclaim_deal(deal_id)`: routes through the same expiry dispatch (`expiry_policy` + tally) |

## Tally outcomes

| `(payer_sig, recipient_sig)` | Status     | Money flow                                                 |
| ---------------------------- | ---------- | ---------------------------------------------------------- |
| `Yes` + `Yes`                | `Settled`  | R: `amount − EF + DC/2 − LF`; P: `DC/2 − LF`; sub keeps EF |
| `No` + `No`                  | `Aborted`  | P: `amount − EF + DC/2 − LF`; R: `DC/2 − LF`; sub keeps EF |
| `Yes` + `No` (or vice versa) | `Disputed` | Funds locked pending arbitration                           |
| `Empty` + anything           | `Funded`   | No movement; deal waits                                    |

`creation_fee` was deposited at create and lives in the treasury subaccount throughout the deal's lifetime: every terminal leaves it untouched.

`Aborted` and `Refunded` use **identical** fee math. The difference is the audit trail: `Aborted` is a bound deal whose effective signatures are both `No` (signed, or silence under `RefundToPayer`), `Refunded` a tip that expired unclaimed.

## Cancel / reject before consent

If the payer cancels (or the recipient rejects) BEFORE the recipient consents, the payer's create-time deposit (`amount + DC/2`) is refunded back to them minus one outgoing ledger fee. The `creation_fee` is already in the treasury and stays there (forfeited by design: it's the cost of having created a deal that consumed system resources). A recipient's reserve that did not cover one ledger fee at create is not returned: it stays in the subaccount, and the deal still ends.

If the `creation_fee` pull fails at create, `create_deal` returns `CreationFeeRequired`, cancels the deal and refunds the deposit. When that refund fails too, the deal records the deposit and it waits in the subaccount of the cancelled deal: `cancel_deal` on it sends the payer back at most that recorded deposit, minus one ledger fee, and a second call moves nothing. Money in the subaccount that the deal does not record (for example tokens someone sent to it directly) is never sent to anyone.

If the recipient's `consent_deal` pulled its reserve but the reply was lost, the consent stays `Pending` and the deal records the pull as unanswered. A retry of the consent finishes it while the deal has not expired. A cancel or reject first checks the subaccount balance: if the reserve landed, it is returned to the recipient (minus one ledger fee) together with the payer's deposit, so it is never stranded, even after expiry, when the consent can no longer be finished.

The payer's return and the recipient's are two transfers. The payer's is recorded on the deal (`pending_payout`, target `Cancelled` or `Rejected`) as soon as it lands, so if the recipient's fails (the ledger is unavailable, or raised its fee above `DC/2`), a retry of the same `cancel_deal` or `reject_deal` sends only the recipient's and never pays the payer twice. The other call is refused until it is done.

## At expiry

The 5-min housekeeping sweep (or a manual `reclaim_deal`) fills in any missing signature as the deal's `expiry_policy` says, then re-runs the tally. A signature a party gave always stands. `ReleaseToRecipient` (the default) counts a missing signature as `Yes`, `RefundToPayer` as `No`, and `OpenDispute` as the opposite of the other signature, so any silence opens a dispute.

| Before expiry           | `ReleaseToRecipient` (default) | `RefundToPayer` | `OpenDispute` |
| ----------------------- | ------------------------------ | --------------- | ------------- |
| both `Empty`            | `Settled`                      | `Aborted`       | `Disputed`    |
| one `Yes` + one `Empty` | `Settled`                      | `Disputed`      | `Disputed`    |
| one `No` + one `Empty`  | `Disputed`                     | `Aborted`       | `Disputed`    |
