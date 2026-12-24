# Add or change an endpoint

Adding a method, a field or a variant is compatible for PandaMe. Removing or renaming one is not, and
needs the owner first, as does a new `EscrowError` variant ([`governance.md`](../governance.md#what-needs-the-owner-first)).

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
