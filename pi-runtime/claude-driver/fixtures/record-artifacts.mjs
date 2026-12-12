// Records Claude Code's claude-artifacts server as a signed-in Claude chat sees it, into
// claude-artifacts-tools.json (read by ../artifacts.test.mjs). Run it signed in to claude.ai, after
// an SDK bump, from the repo root:
//
//   node pi-runtime/claude-driver/fixtures/record-artifacts.mjs [out.json] [--descriptions]
//
// It starts the installed SDK's query() with the driver's tool options (BUILTIN_TOOLS, with
// Artifact; DISALLOWED_TOOLS minus the Artifacts tools, so every one the server has shows up), sends
// one prompt and stops at system/init. No model reply is asked for unless --descriptions: then the
// Messages request goes to a 127.0.0.1 stub that keeps only the request's `tools` (each tool's
// description and input keys; request headers are never read or written) and answers 400.
// Output: tool names, annotations, descriptions; nothing about the account but that it is signed in.
import { readFileSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const runtime = join(here, "..", "..");
const require = createRequire(join(runtime, "package.json"));
const sdkMain = require.resolve("@anthropic-ai/claude-agent-sdk");
const sdkPkg = JSON.parse(readFileSync(join(dirname(sdkMain), "package.json"), "utf8"));
const { query } = await import(sdkMain);
const { BUILTIN_TOOLS, DISALLOWED_TOOLS } = await import(join(runtime, "claude-driver", "driver.ts"));
const { ARTIFACTS_PREFIX, ARTIFACTS_SERVER } = await import(join(runtime, "policy", "claude-artifacts.ts"));

const args = process.argv.slice(2);
const out = args.find((arg) => !arg.startsWith("--")) ?? join(here, "claude-artifacts-tools.json");
const descriptions = args.includes("--descriptions");

const captured = [];
let base;
if (descriptions) {
  const server = createServer((req, res) => {
    let body = "";
    req.on("data", (chunk) => (body += chunk));
    req.on("end", () => {
      if (req.method === "POST" && req.url.startsWith("/v1/messages") && !req.url.includes("count_tokens")) {
        try {
          captured.push(JSON.parse(body).tools ?? []);
        } catch {}
      }
      res.writeHead(400, { "content-type": "application/json" });
      res.end(JSON.stringify({ type: "error", error: { type: "invalid_request_error", message: "record-artifacts stub" } }));
    });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  base = `http://127.0.0.1:${server.address().port}`;
  server.unref();
}

const items = [{ type: "user", message: { role: "user", content: "Reply with the single word: ok" }, parent_tool_use_id: null }];
let closed = false;
let wake;
const input = {
  async *[Symbol.asyncIterator]() {
    while (true) {
      while (items.length) yield items.shift();
      if (closed) return;
      await new Promise((resolve) => (wake = resolve));
    }
  },
};
const env = { ...process.env, ENABLE_CLAUDEAI_MCP_SERVERS: "false", CLAUDE_CODE_ARTIFACT: "1", CLAUDE_CODE_ARTIFACT_DELETE: "1", CLAUDE_AGENT_SDK_CLIENT_APP: "cypher-record-artifacts/1", ...(base ? { ANTHROPIC_BASE_URL: base } : {}) };
for (const key of Object.keys(env)) if (key.startsWith("CYPHER_") || key.startsWith("PI_")) delete env[key];
const q = query({
  prompt: input,
  options: {
    cwd: tmpdir(),
    model: "claude-haiku-5-5",
    tools: BUILTIN_TOOLS,
    disallowedTools: DISALLOWED_TOOLS.filter((name) => !name.startsWith(ARTIFACTS_PREFIX)),
    settingSources: [],
    settings: { disableClaudeAiConnectors: true },
    persistSession: false,
    env,
    canUseTool: async () => ({ behavior: "deny", message: "record-artifacts" }),
  },
});
const timer = setTimeout(() => {
  console.error("record-artifacts: no init within 90 s");
  process.exit(1);
}, 90_000);

const signedIn = Boolean((await q.initializationResult())?.account?.subscriptionType);
const it = q[Symbol.asyncIterator]();
let init;
while (!init) {
  const { value, done } = await it.next();
  if (done) break;
  if (value?.type === "system" && value.subtype === "init") init = value;
}
let status;
for (let i = 0; i < 20; i++) {
  status = (await q.mcpServerStatus()).find((server) => server.name === ARTIFACTS_SERVER);
  if (!status || status.status !== "pending") break;
  await new Promise((resolve) => setTimeout(resolve, 1000));
}
if (descriptions) {
  while (!captured.some((tools) => tools.length)) {
    const { done } = await it.next();
    if (done) break;
  }
}
clearTimeout(timer);
closed = true;
wake?.();
q.close();

if (!signedIn || !status) {
  console.error(`record-artifacts: ${signedIn ? `no ${ARTIFACTS_SERVER} server in this session` : "not signed in to claude.ai"}; nothing written`);
  process.exit(1);
}
const sent = captured.find((tools) => tools.length) ?? [];
const inInit = new Set(init?.tools ?? []);
const recording = {
  about:
    "Claude Code's claude-artifacts MCP server as a signed-in Claude chat sees it with the driver's options (tools incl. Artifact, CLAUDE_CODE_ARTIFACT=1), recorded by fixtures/record-artifacts.mjs. Every tool here must have a row in policy/claude-artifacts.ts and vice versa (artifacts.test.mjs); the installed SDK's CLI must be the one recorded, else re-record signed in.",
  sdk: sdkPkg.version,
  cli: String(init?.claude_code_version ?? sdkPkg.claudeCodeVersion),
  recorded: new Date().toISOString().slice(0, 10),
  server: { name: status.name, source: status.source, status: status.status },
  initTools: init?.tools ?? [],
  // The signed-out init cannot be recorded here (it needs no keychain access): kept from the last recording.
  ...(() => {
    try {
      const { signedOutInitTools, signedOutNote } = JSON.parse(readFileSync(join(here, "claude-artifacts-tools.json"), "utf8"));
      return signedOutInitTools ? { signedOutInitTools, signedOutNote } : {};
    } catch {
      return {};
    }
  })(),
  tools: (status.tools ?? []).map((tool) => {
    const model = sent.find((entry) => entry.name === `${ARTIFACTS_PREFIX}${tool.name}`);
    return { name: tool.name, inInit: inInit.has(`${ARTIFACTS_PREFIX}${tool.name}`), annotations: tool.annotations ?? {}, description: model?.description ?? null, inputKeys: model ? Object.keys(model.input_schema?.properties ?? {}).sort() : null };
  }),
};
writeFileSync(out, `${JSON.stringify(recording, null, 1)}\n`);
console.log(`record-artifacts: ${recording.tools.length} tools of ${ARTIFACTS_SERVER} (CLI ${recording.cli}) → ${out}`);
setTimeout(() => process.exit(0), 300);
