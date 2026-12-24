# PR & CI

Everything needed to open a green pull request. A pull request has one purpose and starts from `main`;
work splits into parallel pull requests rather than a stack (rules 2 and 3 of the
[code standard](code-standard.md)).

## 1. PR title

[Conventional Commits](https://www.conventionalcommits.org/): `verb(scope): description`. The scope is
optional but wanted, and the title becomes a line of the changelog. From the history:

- `fix(disputes): record the ledger fee each panel transfer actually paid`
- `perf(storage): index deals and disputes so calls and sweeps stop scanning every deal`
- `ci(checks): cache cargo in the lint job`

### Verbs

| verb       | when                                                               |
| ---------- | ------------------------------------------------------------------ |
| `feat`     | new endpoint, new lifecycle state, new public capability           |
| `fix`      | bug fix                                                            |
| `refactor` | internal change with no behaviour change                           |
| `perf`     | performance improvement                                            |
| `docs`     | docs only (incl. `docs/ai/**`, `docs/rfcs/**`, READMEs)            |
| `test`     | unit / integration tests only                                      |
| `chore`    | misc maintenance (dependency bumps, version, release housekeeping) |
| `build`    | build system / packaging                                           |
| `ci`       | CI workflows / actions                                             |

### Scope

Single word or comma-separated list of affected areas. Use the existing
vocabulary so it shows up grouped in changelogs:

- `deals`, `disputes`, `fees`, `icrc7`, `admin`, `reliability`, `storage`,
  `validation`, `ledger`, `housekeeping`, `scripts`, `checks`, `release`, `cargo-deps`, `cargo-deps-dev`,
  `npm-deps`, `npm-deps-dev`, `rust`, `github-actions`, `clippy`, `rfc`, `ai` (for `docs/ai/**` updates).

If you introduce a new scope, keep it short and lowercase, no spaces.

### Breaking changes

If your change breaks the public Candid interface (`escrow.did`),
mark the title with `!`:

```
feat(deals)!: rename DealView field `metadata` to `details`
```

…and add a `BREAKING CHANGE:` block in the body explaining what
callers (currently: PandaMe) need to do.

A breaking change needs the owner first
([`governance.md`](governance.md#what-needs-the-owner-first)).

## 2. PR body: template

Honor [`.github/pull_request_template.md`](../../.github/pull_request_template.md):

```markdown
# Motivation

<!-- Describe the motivation that lead to the PR -->

# Changes

<!-- List the changes that have been developed -->

# Tests

<!-- Please provide any information or screenshots about the tests that have been done -->
```

Rules:

- **All three sections are required.** Don't leave them empty. Even tiny PRs benefit from one bullet per section.
- **Use the exact section headings** (`# Motivation`, `# Changes`, `# Tests`).
- **Do not hard-wrap lines.** Write one line per paragraph or list item and let the GitHub renderer wrap. Hard-wrapping at ~80 columns (a default many models fall back to) breaks rendering inside lists, blockquotes, and tables, and makes later edits in the GitHub UI ugly. This applies to the PR body only: source files still follow `rustfmt.toml`.
- **Mention RFC numbers** in `# Motivation` whenever the PR implements a piece of an accepted RFC (e.g. "Implements step 2 of RFC-001, dispute resolution.").
- **Mention `docs/ai/` updates** under `# Changes` whenever the [meta-update rule](./governance.md#meta-update-rule) fired.
- **For Candid-breaking changes**, include a `BREAKING CHANGE:` block in `# Changes` listing the field / variant that changed and what callers must do.
- **For changes that need a coordinated frontend update**, call out the matching PandaMe PR in `# Motivation` so a reviewer can sequence the deploy.

## 3. One purpose

Rule 2 decides: a title that needs an "and" is two pull requests. Two cases that come up here:

| Change                                  | How to split it                                                             |
| --------------------------------------- | --------------------------------------------------------------------------- |
| A new endpoint and its `escrow.did`     | One pull request: the generated file belongs with its source.               |
| A shared helper and the callers to move | One, when they are all the same duplicate. The helper alone proves nothing. |

## 4. Local quality gates

From the repo root, before opening the PR:

```bash
# Rust + workspace
npm run format               # prettier + scripts/format.sh
npm run lint                 # prettier --check + scripts/lint.sh (clippy + did + sh + yaml)
npm run quality              # = format && lint, in one shot

# Tests
npm run test                 # unit tests
npm run test:integration     # pocket-ic suite (slow; required before push)

# Candid
npm run did                  # regenerate escrow.did + format + lint
                             # commit the regenerated .did with the source change

# Build
npm run build                # cargo build --release via scripts/build.sh
```

The CI workflow [`.github/workflows/checks.yml`](../../.github/workflows/checks.yml)
runs `format` and `lint`. The
[`.github/workflows/tests.yml`](../../.github/workflows/tests.yml)
workflow runs unit + integration. On a pull request, the `format` job
commits what `npm run format` changed (`🤖 Apply formatting changes`) with
the av-automation app token (`vars.RELEASE_BOT_APP_ID`,
`secrets.RELEASE_BOT_PRIVATE_KEY`), Dependabot's pull requests included: the
key is both an Actions and a Dependabot secret. The job's own token is
read only: only the app token writes. On forks, `main`, tags and the merge
queue it can't commit, so it fails and you run `npm run format` locally. The app has no `workflows` permission: a formatting change to
`.github/workflows/` is always committed by hand.

## 5. CI jobs you must keep green

| Workflow             | Job(s)                | What it runs                                                |
| -------------------- | --------------------- | ----------------------------------------------------------- |
| `checks.yml`         | `format`              | `npm run format`; commits the changes on a pull request.    |
| `checks.yml`         | `lint`                | `npm run lint` (prettier `--check` + clippy + did/sh/yaml). |
| `checks.yml`         | `checks-pass`         | Aggregator, required to merge.                              |
| `tests.yml`          | `unit`                | `npm run test:unit`.                                        |
| `tests.yml`          | `integration`         | `npm run test:integration` (`pocket-ic`).                   |
| `tests.yml`          | `tests-pass`          | Aggregator, required to merge.                              |
| `release-please.yml` | release-please        | On every push to `main`: keeps the release PR up to date.   |
| `release.yml`        | wasm, candid, release | When a GitHub Release is published: attaches wasm + candid. |

If your change is doc-only, the `format` and `lint` jobs still run
because they cover the whole repo. The `tests` workflow runs too,
but a doc-only change can't break it (no Rust source touched), so it
passes trivially.

The `lint` job also builds the canister and compares its interface with `escrow.did` (`scripts/did.sh --check`): a change to an endpoint or a Candid type, doc comments included, fails until `npm run did` is committed.

Two rules keep the jobs from hanging on setup:

- Every job sets `timeout-minutes`, so a stuck step fails instead of running until GitHub cancels it.
- Jobs that only build and test (including the release wasm build) call `./.github/actions/prepare` with `lint-tools: 'false'`: they skip shfmt, cargo-binstall, cargo-sort, zizmor, candid-extractor and yq. The release wasm build installs only ic-wasm, through `scripts/setup`, and builds it from source: it rewrites the wasm people install, so it does not come from a binary nobody checked. Steps that run `cargo-binstall` get `GITHUB_TOKEN`, because without it the tool hits GitHub's anonymous API limit and retries with no upper bound.

The `lint` job restores `~/.cargo/registry`, `~/.cargo/git` and `target` (key: `Cargo.lock`, every `Cargo.toml` and `rust-toolchain.toml`, since a manifest can change dependency features without touching the lock) so clippy does not rebuild every dependency, and only a push to `main` saves them (`actions/cache/restore` and `actions/cache/save`, as in icdc-core): no pull request, queue or tag run can write a cache that a later run restores. Never use plain `actions/cache` here: it saves on every run, and zizmor's cache-poisoning audit fails on a workflow that also runs on tags.

### What lint refuses

Besides formatting, clippy, shellcheck and zizmor, `npm run lint` holds a few limits at the level the code had when they were added. They only tighten: a pull request that brings a number down lowers its limit too, and none is ever raised.

| Check                          | Limit                                                                                                            |
| ------------------------------ | ---------------------------------------------------------------------------------------------------------------- |
| `clippy.toml`                  | Lines, arguments and complexity of a function. Complexity is checked on the canister, not on the tests.          |
| `scripts/lint.rust.sh`         | No `unwrap()`, `expect()`, `panic!`, `unreachable!`, `todo!` or `unimplemented!` in the canister.                |
| `scripts/lint.size.sh`         | 500 lines per Rust file, except the listed files, which may only shrink.                                         |
| `scripts/lint.duplication.sh`  | The share of duplicated Rust lines (`.jscpd.json`).                                                              |
| `scripts/lint.dead.sh`         | No public item that only its own unit tests use.                                                                 |
| `scripts/lint.suppressions.sh` | The number of silenced lints, and no skipped test.                                                               |
| `scripts/lint.dashes.sh`       | No em dash, and no en dash between spaces (rule 14), except the files counted in `scripts/lint.dashes.baseline`. |

### Releases

Releases follow release-please, as in the maintainer's other canister repos:

1. Every merge to `main` runs `release-please.yml`, which opens or updates a
   `chore(release): vX.Y.Z` PR. It bumps `Cargo.toml`, `package.json` and
   `.release-please-manifest.json`, writes `CHANGELOG.md` from the PR titles,
   and commits the refreshed `Cargo.lock` and `package-lock.json`.
2. A maintainer merges that PR when the version should ship. Agents never
   merge it.
3. release-please then tags `vX.Y.Z` and publishes the GitHub Release.
   That fires `release.yml`, which builds `escrow.wasm.gz` and attaches it
   with `escrow.did` to the release. It builds with
   `npm run build -- --candid-metadata`, which embeds the public
   `candid:service` metadata that `dfx deploy` adds by itself: the asset
   can be installed as is (`dfx canister install --wasm`) and still shows
   its interface to dfx, the dashboard and Candid UI.

Pre-1.0, `feat` bumps the patch and a breaking change bumps the minor.
release-please runs with a GitHub App token (`vars.RELEASE_BOT_APP_ID`,
`secrets.RELEASE_BOT_PRIVATE_KEY`): a release made with `GITHUB_TOKEN`
would not trigger `release.yml`. A release does not deploy: staging and
production deploys stay manual.

`CHANGELOG.md` is in `.prettierignore`: release-please writes it in its own
markdown style (`*` bullets, no blank line after headings) and rewrites the
release branch on every run, so a formatted copy would not survive.

## 6. After CI fails

- **`format` failed** → the changes couldn't be committed (fork, `main`,
  merge queue, or a workflow file): run `npm run format` locally and push
  the formatting changes. Don't bypass with `cargo fmt -- --check` overrides.
- **`lint` failed** → run `npm run lint` locally. Common catches:
  - `clippy::*` warnings: fix the code. `#[allow(...)]` is refused by a lint; when a
    suppression really is needed, use `#[expect(...)]` with a reason.
  - A `Result` type in `escrow.did`: give the endpoint a named result enum.
  - Shell scripts: `shellcheck` runs on every script git tracks.
- **`unit` / `integration` failed** → reproduce locally with
  `npm run test` / `npm run test:integration`. Don't `#[ignore]` to
  go green; either fix the code or fix the test.
- **`checks-pass` / `tests-pass` red but children green** → the
  aggregator has a stale cache; push an empty no-op commit or rerun.

## 7. Updating an existing PR

- **Add commits.** Never `git push --force` to a PR branch. Don't
  `git commit --amend` after pushing. Don't rebase a PR onto `main` to
  "tidy history".
- **What counts as "the user explicitly asks":** the user names the
  operation directly; any unambiguous phrasing works. Examples that
  count: "force-push", "force push", "push --force", "push -f",
  "amend", "amend the commit", "git commit --amend", "rebase",
  "git rebase", "rewrite history", "rewrite the history". Selecting
  a multi-choice option whose label itself contains one of those
  phrases also counts. Anything else **DOES NOT** count, including:
  - "do what you think is best",
  - "do what's most correct" / "do it the idiomatic way",
  - "do it your way" / "use your judgement",
  - approval of a stacked-PR plan,
  - approval of a refactor that would "look cleaner" in the originating PR.

  If in doubt, **add a new commit** even if the result looks messier.
  Squash-merge tidies history at merge time; force-push destroys it.

- When the agent is offering choices, the **default** must always be
  the no-force-push option. Do not put a force-push option first, and
  do not pick a force-push option in response to delegated decisions.
- Typical legitimate reasons a user might ask for a force-push include
  removing an accidentally-committed secret (rotate the secret afterwards
  too) or recovering from a catastrophic mistake. These are illustrative,
  not an exhaustive whitelist.
- If you need to drop a commit, push a new revert commit instead.

## 8. CODEOWNERS auto-routing

[`.github/CODEOWNERS`](../../.github/CODEOWNERS) routes reviews. Agents
do not assign reviewers: the file does it.

## 9. Cross-repo coordination (PandaMe)

[`../pandame/`](https://github.com/RetroPandaClub/pandame) is the SvelteKit frontend. It pulls
this canister's `escrow.did` via its own `npm run did` script, at the version
`ESCROW_REF` pins in its `scripts/import-candid.sh`.
Coordinate when:

1. **Adding a new public endpoint** to `escrow.did`. PandaMe's call
   sites won't see it until they raise `ESCROW_REF` and rerun `npm run did`. Land the escrow
   change first; open a follow-up PR in `../pandame/`.
2. **Renaming or removing a Candid type / field / variant**. This
   breaks PandaMe's TypeScript bindings. Land the rename in escrow,
   then immediately open the matching `../pandame/` PR.
3. **Adding a variant to a type a reply carries**, an error included.
   The build stays green, but a client that does not know the variant
   cannot read the reply
   ([why](workflows/add-an-endpoint.md#what-an-older-client-survives)).
   PandaMe raises `ESCROW_REF` before that canister goes to production.

If your escrow PR requires a PandaMe PR, name it in
`# Motivation` so a reviewer can sequence the merges.
