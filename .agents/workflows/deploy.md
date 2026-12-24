---
description: local + staging + production deployment workflow for the escrow canister
---

The escrow canister supports three deploy targets, all driven by
`dfx`. The `package.json` wraps each one as an npm script.

> [!IMPORTANT]
> `npm run deploy:staging` and `npm run deploy:prod` touch **real**
> canisters with **real** funds. **Never** run them without an
> explicit user prompt.

## Local

For iterating locally against a fresh dfx replica.

1. Start the local replica (in a separate terminal):

   ```bash
   dfx start --clean --background
   ```

2. Build + deploy:

   ```bash
   npm run deploy
   ```

   Wraps `dfx deploy --network local --upgrade-unchanged`.

3. (Optional) Run the integration suite, which spins up its own
   `pocket-ic` instance and is independent of the local replica:

   ```bash
   npm run test:integration
   ```

## Staging

`canister_ids.json` pins the staging canister id
(`umxj5-niaaa-aaaae-af2sq-cai`).

```bash
dfx canister stop escrow --network staging
npm run deploy:staging
dfx canister start escrow --network staging
```

Wraps `dfx deploy --network staging --upgrade-unchanged`. Requires
controller credentials in your local dfx identity.

**Stop the canister first.** `dfx deploy` does not. Stopping waits for the
calls that are waiting on a ledger; an upgrade in the middle of one loses
what its reply would have done, and a `create_deal` cut there can leave a
deal that says its creator paid when it did not. The canister stays stopped
after the upgrade, also when it fails: always run the `start`.

> [!IMPORTANT]
> Don't run this from an agent. Surface the request to the user.

## Production

```bash
dfx canister stop escrow --ic
npm run deploy:prod
dfx canister start escrow --ic
```

The first deploy has nothing to stop or start.

Wraps `dfx deploy --ic --upgrade-unchanged`.

`canister_ids.json` has no production canister yet. The first run
creates one, spends cycles on it and writes its id there: commit that
change at once, or the next checkout creates another canister.

Before anyone uses that new canister, a controller:

1. Decides which ledgers it takes. The defaults (`DEFAULT_LEDGERS`)
   include TESTICP, a token from a faucet: deals in it cost nothing, yet
   they raise the reliability score. `admin_remove_allowed_ledger`
   removes it.
2. Registers the arbitrators with `admin_register_arbitrator`, at least
   as many as a panel has seats (`panel_size`, three by default) and some
   to spare. Without them no dispute can open, and a deal whose parties
   disagree stays `Funded` until there are enough.

> [!IMPORTANT]
> Don't run this from an agent. Surface the request to the user.

## Cutting a release

Releases come from release-please, never from a local command. Every merge
to `main` updates a `chore(release): vX.Y.Z` PR; a maintainer merges it,
release-please tags the version and publishes the GitHub Release, and
[`.github/workflows/release.yml`](../../.github/workflows/release.yml)
attaches the canister WASM and the did. See
[`docs/ai/pr-and-ci.md#releases`](../../docs/ai/pr-and-ci.md#releases).

> [!IMPORTANT]
> Agents never merge the release PR. Surface it to the user.

## Coordinating with PandaMe

Whenever the canister releases a new version, the PandaMe frontend
should pick up the new `escrow.did`:

1. Open `../pandame/`.
2. Set `ESCROW_REF` in `scripts/import-candid.sh` to the new tag.
3. Run `npm run did`: it fetches `escrow.did` at that tag and
   regenerates the TS bindings.
4. Open a follow-up PR in PandaMe with title
   `chore(declarations): bump escrow bindings to v<NEW_VERSION>`.
5. If the new version added endpoints PandaMe wants to consume,
   that's a separate `feat:` PR following the bindings bump.

See [`docs/ai/pr-and-ci.md#9-cross-repo-coordination-pandame`](../../docs/ai/pr-and-ci.md#9-cross-repo-coordination-pandame).

## Troubleshooting

- **`pocket-ic` integration tests fail with "binary not found".**
  The tests download the server by themselves, so check the network, or
  point `POCKET_IC_BIN` at a binary you have
  ([testing](../../docs/ai/testing.md)).
- **`cargo build` fails after a Rust toolchain bump.** Confirm
  `rust-toolchain.toml` matches what's installed (`rustup show`); if
  it doesn't, `rustup install` the pinned version.
- **`npm run did` produces a `.did` diff against an unrelated change.**
  Likely a `candid` or `candid-extractor` bump. Commit the regenerated
  `.did` together with the bump.

## See also

- [`docs/ai/pr-and-ci.md`](../../docs/ai/pr-and-ci.md): the full CI matrix.
- [`src/escrow/README.md`](../../src/escrow/README.md): the canister
  README (deal lifecycle, ICRC-7 NFT views, scaling roadmap).
