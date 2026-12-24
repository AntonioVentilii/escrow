# Add or change an endpoint

Some changes need the owner first ([`governance.md`](../governance.md#what-needs-the-owner-first)).

## What an older client survives

PandaMe talks to the canister with the interface it pinned in `ESCROW_REF`, so for a while it is older than
the canister.

| Change                                                                 | The older client                                                                   |
| ---------------------------------------------------------------------- | ---------------------------------------------------------------------------------- |
| A new method, a new field in a reply, a new `opt` field in an argument | Works.                                                                             |
| A new field that is not `opt` in an argument                           | Every call of that method fails.                                                   |
| A new variant in a reply (`Asset`, `DealStatus`, `EscrowError`)        | Works until the canister returns it. Then the whole reply fails, a whole list too. |
| A new variant inside an `opt` field (`pending_transfer`)               | Reads the field as empty.                                                          |
| Something removed or renamed                                           | Fails where it used it. A removed `opt` field of a reply reads as empty.           |

So a new variant is merged here first, then PandaMe raises `ESCROW_REF`, and only then the canister that
returns it is deployed to production.

## Steps

1. **Types.** Arguments in `api/<area>/params.rs`, views and the `*Result` enum in
   `api/<area>/results.rs`. The result is a named enum, never `Result`: `scripts/lint.did.sh` refuses it.
2. **Rules.** Write what may be refused in `validation.rs`, pure, with one unit test per refusal. A new
   refusal reuses an `EscrowError` variant when one fits.
3. **Flow.** Write it in `services/<area>.rs`, with the caller and the time as arguments.
4. **Endpoint.** In `api/<area>/api.rs`: `#[update]` or `#[query]`, the guard, one call to the service,
   `.into()`. The doc comment ends up in `escrow.did` and in PandaMe: say what the method does and who may
   call it, without issue numbers.
5. **Candid.** `npm run did`, and commit `escrow.did` with the code.
6. **Tests.** The list is in [`testing.md`](../testing.md#what-a-state-changing-flow-needs).
7. **Docs.** The tables of [`src/escrow/README.md`](../../../src/escrow/README.md), and the page in
   `docs/flows/` when a flow changes.
