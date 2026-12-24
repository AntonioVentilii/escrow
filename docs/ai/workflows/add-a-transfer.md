# Send tokens in a new place

A transfer can land while its reply is lost, and two transfers are never atomic. The reasons behind each
step are in [`patterns.md`](../backend/patterns.md#icrc-ledger-calls).

1. **Name the leg.** Add a `TransferLeg` variant with the next free code. A code is written on the ledger for
   good, so it is never renumbered. The same economic leg sent by two flows shares one variant.
2. **Take the lock** with `lock_deal` and read the deal again under it.
3. **Send it** with `ledger::send_deal_transfer`, or `send_deal_payout` when a later amount depends on the fee
   this transfer paid. Never call the ledger from a service.
4. **Store the block index** in the same message, before the next `await`.
5. **More than one transfer?** Record each as soon as it lands (`pending_payout`, or a field of its own), and
   have a retry skip what is recorded.
6. **Say who retries.** The caller again, the expiry sweep, the dispute sweep: at least one must still be able
   to finish after every deadline has passed. If none can, the money is stuck.
7. **Test** the double call, the stop between two transfers and the lost reply
   ([`testing.md`](../testing.md#what-a-state-changing-flow-needs)).
