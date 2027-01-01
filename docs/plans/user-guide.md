# A user guide for users

**Status:** Proposed. Carries out [Decision 0041](../architecture/decisions/0041-users-and-developers-get-separate-books.md), for
[#338](https://github.com/gpu-eda/Jacquard/issues/338) and [#336](https://github.com/gpu-eda/Jacquard/issues/336).

## Phase 1 — the pages a new reader sees first

1. Rewrite the introduction: what Jacquard does, who it's for, its main limits, and where to go next.
2. Make the README, Installation and Getting Started match the released package, and say where a step needs a build from source.
3. Write a reference page for the `cosim` config file: how to pass it, a small complete example, and each field's type, unit and default. Link to it from every
   page that shows part of the config. A test compares its fields with the code's.
4. Make an unknown field in the config an error that names the field.
5. Group the sidebar by what a reader wants to do: start, prepare a design, run it, check timing, debug, and look things up.

**Exit:** every command in the README, Installation and Getting Started has been run as written, on macOS and on Linux.

## Phase 2 — two books

1. Move the guide to `docs/guide/` with `docs/scripts/move_doc.py`, and give it its own `book.toml` and `SUMMARY.md`.
2. Build the developer docs at `/dev/`, without plans, spikes and archived decisions.
3. Add a small mdBook preprocessor that turns links to the other book, or to pages that aren't rendered, into working addresses.
4. Redirect every address that moves or goes, including pages that were removed earlier.
5. Update what depends on the paths: the docs jobs in `ci.yml` and `release.yml`, `check_doc_links.py`, the version picker, and the changelog links
   that `release.yml` rewrites.

**Exit:** each address in the site's current list either works or redirects, checked by a script. The same search finds only guide pages.

## Phase 3 — one audience on each page

Go through the guide page by page. Keep what someone needs to run Jacquard and trust its results, including limits. Move how it works to the architecture
docs, unless they already say it.

1. Timing first, because it has the most overlap: `timing-simulation`, `timing-correctness`, `timing-model-extensions`, `timing-validation` and
   `timing-violations`. Users need at most two pages. The rest is for developers.
2. Then `adding-a-pdk`, `selective-x-propagation`, `jtag-debug`, `input-netlist` and `why-jacquard`.
3. Then the others.

**Exit:** no guide page mentions a decision, a plan or a source file. `scripts/check.sh` has a check for it, which covers each page once it's done.
The rule is in `docs/prose-style.md`.
