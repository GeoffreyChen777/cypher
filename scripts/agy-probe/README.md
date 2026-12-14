# agy ACP probe (docs/design/antigravity.md, probe 3)

A thin ACP client against the owner's unmodified `agy acp`, plus a test plugin whose PreToolUse
hook is inert unless `CYPHER_PROBE_HOOK` is set. Never reads agy's credentials.

```sh
agy plugin install scripts/agy-probe/plugin      # writes ~/.gemini/config/plugins/cypher-agy-probe
node scripts/agy-probe/probe3.mjs <empty workspace with a.txt> <out dir>   # out/../hook.mjs must exist
agy plugin uninstall cypher-agy-probe            # undo
```

`probe3.mjs` expects `hook.mjs` at `<out>/../hook.mjs`; copy it there. One prompt (three tool
calls); it records `wire.jsonl` and `hook.jsonl` in `<out>`. agy needs its own sign-in and writes
`~/.gemini`, so in Cypher's sandbox it must run escalated. Each fresh session spends ~11k input
tokens of the weekly free quota.
