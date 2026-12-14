# Leftover audit (2026-12-14/15)

Branch `cypher/leftover-audit` from origin/main `1d53fa62` (released 0.4.14), commit only. One step of an
unattended plan: re-check every open item in the reports since 2026-11-20 (`git log --since=2026-11-20 --name-only
-- docs/development docs/design`) against main, fix the small defects nobody else owns, record the rest.

**Status: in progress.** This file is committed early and updated as items are checked.

## How the list was built

- Every Markdown file under `docs/development` and `docs/design` touched since 2026-11-20 (52 files). Sections whose
  heading says open / not done / follow-up / leftovers / not verified / not checked / still / left were extracted
  (about 3,000 lines) and read; the reports without such headings were read where they keep open items in tables
  (the agy round audits).
- Items owned by the five parallel steps are marked "owned by step N" and not worked on:
  step 1 `cypher/linux-it-sigsegv`, step 2 `cypher/no-flakes-2`, step 3 `cypher/sync-e2e-gaps`,
  step 4 `cypher/permission-runtime-gaps`, step 5 `cypher/ui-leftovers`.
- Owner design decisions and items waiting on outside events are "out of scope".
- Leftover simulators, dev instances and scratch folders listed in the reports are housekeeping, not defects; they
  are summarised once at the end, not per item.

## Items

(table follows as items are checked)
