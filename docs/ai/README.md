# Agent docs

What an agent or a person needs before changing this repository. Start from
[`AGENTS.md`](../../AGENTS.md), then read only the page you need.

| Page                                                                   | What it holds                                                              |
| ---------------------------------------------------------------------- | -------------------------------------------------------------------------- |
| [`code-standard.md`](code-standard.md)                                 | The code standard: the rules every change follows.                         |
| [`governance.md`](governance.md)                                       | Protected paths, what needs the owner, RFCs, which page to update.         |
| [`structure.md`](structure.md)                                         | The whole repository: folders, scripts, CI, docs.                          |
| [`reusability.md`](reusability.md)                                     | The catalog of shared helpers, types, constants, test helpers and scripts. |
| [`testing.md`](testing.md)                                             | Where tests live, how they are written, how to run them.                   |
| [`pr-and-ci.md`](pr-and-ci.md)                                         | Pull request conventions, local gates, CI jobs, releases, PandaMe.         |
| [`backend/README.md`](backend/README.md)                               | The canister: checklist before any change.                                 |
| [`backend/structure.md`](backend/structure.md)                         | The modules of the canister, naming, the state machine.                    |
| [`backend/patterns.md`](backend/patterns.md)                           | The patterns the canister uses, and the anti-patterns not to copy.         |
| [`workflows/add-an-endpoint.md`](workflows/add-an-endpoint.md)         | Adding or changing a canister method.                                      |
| [`workflows/change-stored-state.md`](workflows/change-stored-state.md) | Changing what survives an upgrade.                                         |
| [`workflows/add-a-transfer.md`](workflows/add-a-transfer.md)           | Sending tokens in a new place.                                             |

Design decisions are the RFCs in [`docs/rfcs/`](../rfcs/README.md). The deploy runbook is
[`.agents/workflows/deploy.md`](../../.agents/workflows/deploy.md).
