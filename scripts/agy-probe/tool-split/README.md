# agy tool-split probe (2026-12-11)

Findings: `docs/development/agy-tool-split-probe.md`. Never reads agy's credentials; runs the owner's unmodified `agy acp`.

Layout the probe expects in `<probe dir>` (outside every repo):

- `tpl/` — a tiny git repo (package.json with `node --test`, math.js, math.test.js, docs/notes.md, public/hello.txt,
  a.txt) whose `.agents/agents/` holds the custom agents (examples in `agents/`). Each run copies it to `ws-<name>`.
- `plugin/` — a copy of `scripts/agy-probe/plugin` plus `agents/cyp.md` (throwaway plugin `cypher-agy-probe`).
- `hook.mjs`, `mcp-bash.mjs` from here.

```sh
node probe.mjs <probe dir> [run,run,...]     # needs escalation: agy reads its sign-in and writes ~/.gemini
node summ.mjs <probe dir>/out/<run>          # per prompt: tool calls, permission requests, model text, usage
```

Runs whose names start with `s5`/`p3-plugin` install the throwaway plugin first and uninstall it at the end.
`mcpnames <agents>` tries agent names in turn and skips any session whose agent fell back to the default agent.
Output (`out/`) holds session ids and local paths: keep it out of the repo.
