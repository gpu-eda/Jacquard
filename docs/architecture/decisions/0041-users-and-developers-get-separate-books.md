# Decision 0041 — Users and developers get separate books

**Status:** Proposed

**Relates to:** [the plan](../../plans/user-guide.md), which has the order of the work.

## Context

The documentation site is one book of 125 pages. 26 of them are for people who use Jacquard. The others are 5 pages for contributors, the architecture docs,
54 decisions and spikes, and 33 plans. Guide pages mix the two as well: they cite decisions, source files and project phases, and have about 60 links into the
architecture docs and plans. Someone new can't tell what they need to read.

## Decision

**Each page has one audience, and its folder says which.**

| Book | Source | Address | Contents |
|---|---|---|---|
| User guide | `docs/guide/` | The site's root | How to install and run Jacquard, what it accepts, what its results mean, and reference pages |
| Developer docs | The rest of `docs/` | `/dev/` | Architecture docs, decisions, and the contributor pages |
| Neither | `docs/plans/`, spikes, archived decisions, handoffs | GitHub | Records of work |

- **A guide page doesn't mention decisions, plans or source files.** It can end with one link to the developer docs. `scripts/check.sh` checks this.
- **The guide keeps its addresses,** because it stays at the root.
- **An address that moves redirects to the new one.** A page that's no longer rendered redirects to GitHub. The deploy never deletes files, so without a redirect
  the old page would stay, out of date.

## Consequences

- Links between the books, and to pages on GitHub, need rewriting when a book is built. In the source they stay relative, so that they work on GitHub.
- A change to behaviour can need two edits: what it means for users, and how it works.
- Copies of the docs for past releases stay as they are.

## Options considered

- **One book with better groups in its sidebar.** It's less work, but the pages still share a search and a folder, and nothing stops them from mixing again.
- **Leave the developer docs on GitHub only.** GitHub doesn't draw the `d2` diagrams in the architecture docs.
