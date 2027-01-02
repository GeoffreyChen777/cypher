// The shared tool module (docs/design/runtimes.md §6.1) changed where Cypher's
// tools are defined, not what Pi receives: every `registerTool` definition of
// the permission extension, the bot tools and the memory tools is compared
// with the snapshot taken from the tree before the move (4e75fcf9,
// fixtures/pi-registrations-4e75fcf9.json): names, labels, descriptions, the
// parameters' JSON, prompt snippets and guidelines, Pi's renderers (by
// source hash) and every other field, plus the extensions' commands and event
// handlers. Loaded through the staged Pi's own extension loader.
//
//   CYPHER_PI_RUNTIME_STAGE=<stage> <stage>/bin/node --test <this file>
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

import { snapshot } from "./pi-registrations.mjs";

const stage = process.env.CYPHER_PI_RUNTIME_STAGE;
assert.ok(stage, "CYPHER_PI_RUNTIME_STAGE must point at a staged Pi runtime");
const here = dirname(fileURLToPath(import.meta.url));
const piRuntime = join(here, "..");
const harnessPi = join(here, "..", "..", "crates", "harness", "src", "pi");
const before = JSON.parse(readFileSync(join(here, "fixtures", "pi-registrations-4e75fcf9.json"), "utf8"));

/**
 * Intentional changes to existing tools since the snapshot, by `<extension> <tool>`: each added
 * optional property's exact schema and each updated description segment is asserted, then reverted
 * to the snapshot's shape so the rest of the tool still compares byte for byte.
 */
const CHANGED_SINCE = {
  // A plan step's session started as a goal (docs/design/commands.md §3.2, §9.5).
  "bot-tools start_session": {
    addedProperties: {
      goal: {
        type: "boolean",
        description:
          "Run the prompt as the session's goal: Cypher keeps the session working on it, turn after turn, until it completes or reports a blocker (default off; the session must be on this workspace's device)",
      },
    },
  },
  // Parallel Topics (PR #139): topic-scoped vs standing workspace routines.
  "bot-tools save_routine": {
    addedProperties: {
      scope: {
        anyOf: [
          { type: "string", const: "topic" },
          { type: "string", const: "workspace" },
        ],
        description:
          'Where finished runs surface: "topic" attaches this routine to an open topic (its results post there; default for `once` reminders), "workspace" makes it a standing workspace routine (results appear quietly in Routines; default for recurring/manual routines)',
      },
      topic_chat_id: {
        type: "string",
        description:
          'Open topic chat id to scope this routine to (defaults to the current topic when `scope` is "topic"; pass "" or `scope: "workspace"` to make it a standing workspace routine)',
      },
    },
    description: {
      from: "; its result is posted in this chat",
      to: '. Topic-scoped routines (such as one-off `once` reminders by default, or when `scope` is "topic") post their results back into their topic; standing workspace routines (`scope: "workspace"`, the default for recurring/manual routines) update quietly in Routines without interrupting open topics',
    },
  },
  // Work v2 (docs/design/work-v2.md): topic context anchoring and delegate_work boundary.
  "bot-tools propose_plan": {
    description: {
      from: "Propose a plan for work that takes more than a couple of steps or touches another device. It shows your owner a plan card to approve; once approved, a background session carries it out and reports back here. That session reads only the plan and your owner's last message, not this conversation, so the steps' details must carry whatever else it needs.",
      to: "Propose a plan for multi-step or cross-project/remote-device work, per-step model choices, unapproved/ambiguous designs, or permission elevation above the workspace default (for straightforward single-repo implementation the owner already directed, use delegate_work instead). It shows your owner a plan card to approve; once approved, a background orchestration session carries it out and reports back here. The host automatically attaches a bounded context brief anchored to this topic, so focus the steps' details on the execution plan, constraints, and cross-step handoffs rather than hand-copying the full chat.",
    },
  },
  // Unified synchronous `wait` tool: steer bash away from sleep/poll loops.
  "cypher-permissions bash": {
    addedGuidelines: [
      "For waiting on long-running jobs, CI runs, builds, deployments, or external conditions (like a server becoming ready), prefer the `wait` tool instead of `for`/`while` + `sleep` loops or repeated polling `bash` calls.",
    ],
  },
};

/**
 * Tools added on purpose since the snapshot, by `<extension> <tool>`: each is checked (its label
 * and its parameters), then left out so the rest still compares with the snapshot in order.
 */
const TOOLS_ADDED_SINCE = {
  // Unified synchronous wait tool across Pi, Claude, and Antigravity.
  "cypher-permissions wait": {
    label: "Wait",
    parameters: ["label", "command", "until", "match", "pid", "log_path", "interval", "timeout", "escalate"],
  },
  // Work v2 (docs/design/work-v2.md): single-session delegated background work.
  "bot-tools delegate_work": {
    label: "Delegated work",
    exposure: "model-only",
    parameters: ["title", "project", "prompt", "summary", "worktree", "session", "time_limit_minutes"],
  },
  // A workspace chat in topics (docs/design/workspace-segments.md §6, §7.4); the labels are the
  // chips' (cypher_proto::view::bot_chip_content).
  "bot-tools record_decision": { label: "Decision recorded", parameters: ["decision", "quote", "supersedes"] },
  "bot-tools list_decisions": { label: "Checked decisions", parameters: ["query", "includeInactive"] },
  "bot-tools finish_topic": { label: "Summarized topic", parameters: ["title", "summary"] },
};

/**
 * Fields the permission extension's checked copies take from Pi's own built-in tools, which Pi has
 * changed since the snapshot (Pi 1.5.2 → 1.10.0: find's and grep's glob wording with 1.6.0's
 * relative find patterns, bash's `full_output_error` with 1.6.1). By `<extension> <tool>`: the
 * built-in (`create<Name>ToolDefinition` of the staged Pi) and the paths taken from it. Each must
 * equal the staged Pi's own value; it is then put back to the snapshot's so the rest still
 * compares byte for byte.
 */
const FROM_PI_SINCE = {
  "cypher-permissions find": { factory: "createFindToolDefinition", paths: ["parameters.properties.pattern.description"] },
  "cypher-permissions grep": { factory: "createGrepToolDefinition", paths: ["parameters.properties.glob.description"] },
  "cypher-permissions bash": { factory: "createBashToolDefinition", paths: ["outputSchema.properties.full_output_error"] },
};

const at = (object, path) => path.split(".").reduce((value, key) => value?.[key], object);
function setAt(object, path, value) {
  const keys = path.split(".");
  const parent = keys.slice(0, -1).reduce((node, key) => node[key], object);
  if (value === undefined) delete parent[keys.at(-1)];
  else parent[keys.at(-1)] = value;
}

async function asBeforePiChanged(extension, tool, snapshotTool) {
  const from = FROM_PI_SINCE[`${extension} ${tool.name}`];
  if (!from) return tool;
  const pi = await import(pathToFileURL(join(stage, "pi", "dist", "index.js")).href);
  const builtin = pi[from.factory](process.cwd());
  const copy = structuredClone(tool);
  const parameters = JSON.parse(copy["parameters#json"]);
  for (const path of from.paths) {
    assert.deepEqual(at(copy, path), at(builtin, path), `${extension} ${tool.name}: ${path} is the staged Pi's own`);
    assert.ok(at(copy, path) !== undefined, `${extension} ${tool.name}: ${path} is there`);
    setAt(copy, path, structuredClone(at(snapshotTool, path)));
    if (path.startsWith("parameters.")) setAt(parameters, path.slice("parameters.".length), at(snapshotTool, path));
  }
  copy["parameters#json"] = JSON.stringify(parameters);
  return copy;
}

function notAddedSince(extension, tools) {
  return tools.filter((tool) => {
    const added = TOOLS_ADDED_SINCE[`${extension} ${tool.name}`];
    if (!added) return true;
    assert.equal(tool.label, added.label, `${extension} ${tool.name}: label`);
    if (added.exposure !== undefined) {
      assert.equal(tool.exposure, added.exposure, `${extension} ${tool.name}: exposure`);
    }
    assert.deepEqual(Object.keys(JSON.parse(tool["parameters#json"]).properties), added.parameters, `${extension} ${tool.name}: parameters`);
    return false;
  });
}

function withoutChanges(extension, tool, snapshotTool) {
  const change = CHANGED_SINCE[`${extension} ${tool.name}`];
  if (!change) return tool;
  assert.ok(snapshotTool, `${extension} ${tool.name}: present in snapshot`);
  const copy = structuredClone(tool);
  if (change.addedProperties) {
    const parameters = JSON.parse(copy["parameters#json"]);
    const required = parameters.required ?? [];
    for (const [property, schema] of Object.entries(change.addedProperties)) {
      assert.ok(!Object.hasOwn(snapshotTool.parameters.properties, property), `${extension} ${tool.name}: ${property} is new since snapshot`);
      const field = parameters.properties[property];
      assert.ok(field, `${extension} ${tool.name}: ${property} is there`);
      assert.ok(!required.includes(property), `${extension} ${tool.name}: ${property} is optional`);
      assert.deepEqual(field, schema, `${extension} ${tool.name}: ${property} schema`);
      assert.equal(JSON.stringify(field), JSON.stringify(schema), `${extension} ${tool.name}: ${property} schema bytes`);
      delete parameters.properties[property];
      delete copy.parameters.properties[property];
    }
    copy["parameters#json"] = JSON.stringify(parameters);
  }
  if (change.description) {
    const { from, to } = change.description;
    assert.equal(snapshotTool.description.split(from).length, 2, `${extension} ${tool.name}: snapshot description matches replaced text once`);
    const expected = snapshotTool.description.replace(from, to);
    assert.equal(copy.description, expected, `${extension} ${tool.name}: description`);
    copy.description = snapshotTool.description;
  }
  if (change.addedGuidelines) {
    const expected = [...(snapshotTool.promptGuidelines ?? []), ...change.addedGuidelines];
    assert.deepEqual(copy.promptGuidelines, expected, `${extension} ${tool.name}: promptGuidelines`);
    copy.promptGuidelines = structuredClone(snapshotTool.promptGuidelines);
  }
  return copy;
}

test("registrations: what Pi receives is byte-identical to before the shared tool module", async () => {
  const now = await snapshot(stage, piRuntime, harnessPi);
  const added = new Set();
  const changed = new Set();
  for (const extension of Object.keys(now)) {
    for (const tool of now[extension].tools) {
      const key = `${extension} ${tool.name}`;
      if (TOOLS_ADDED_SINCE[key]) added.add(key);
      if (CHANGED_SINCE[key]) changed.add(key);
    }
    const snapshotTools = new Map((before[extension]?.tools ?? []).map((tool) => [tool.name, tool]));
    now[extension].tools = await Promise.all(
      notAddedSince(extension, now[extension].tools)
        .map((tool) => withoutChanges(extension, tool, snapshotTools.get(tool.name)))
        .map((tool) => asBeforePiChanged(extension, tool, snapshotTools.get(tool.name))),
    );
  }
  assert.deepEqual([...added].sort(), Object.keys(TOOLS_ADDED_SINCE).sort(), "every tool added since is registered");
  assert.deepEqual([...changed].sort(), Object.keys(CHANGED_SINCE).sort(), "every tool changed since is registered");
  assert.deepEqual(Object.keys(now), Object.keys(before));
  for (const extension of Object.keys(before)) {
    assert.deepEqual(now[extension].tools.map((tool) => tool.name), before[extension].tools.map((tool) => tool.name), `${extension}: the same tools, in the same order`);
    for (const [index, tool] of before[extension].tools.entries()) {
      assert.deepEqual(now[extension].tools[index], tool, `${extension} ${tool.name}`);
      assert.equal(now[extension].tools[index]["parameters#json"], tool["parameters#json"], `${extension} ${tool.name}: the schema's bytes`);
    }
    assert.deepEqual(now[extension].commands, before[extension].commands, `${extension}: commands`);
    assert.deepEqual(now[extension].handlers, before[extension].handlers, `${extension}: event handlers`);
  }
});

test("registrations: ask_user through Pi's loader is pi-ask-user 0.17.2's registration (commands.md §4)", async () => {
  // fixtures/pi-ask-user-0.17.2.json was recorded from the package itself (ask-user-fixture.mjs)
  // before step 4 dropped it; the extension that replaces it must register the same tool.
  const fixture = JSON.parse(readFileSync(join(here, "fixtures", "pi-ask-user-0.17.2.json"), "utf8"));
  const loader = await import(pathToFileURL(join(stage, "pi", "dist", "core", "extensions", "loader.js")).href);
  const loaded = await loader.loadExtensions([join(piRuntime, "extensions", "cypher-ask-user.ts")], here);
  assert.deepEqual(loaded.errors, []);
  const [extension] = loaded.extensions;
  assert.deepEqual([...extension.tools.keys()], ["ask_user"]);
  const registered = extension.tools.get("ask_user").definition;
  for (const key of Object.keys(fixture.registration)) {
    if (key === "parameters#json") continue;
    assert.deepEqual(registered[key], fixture.registration[key], key);
  }
  assert.equal(JSON.stringify(registered.parameters), fixture.registration["parameters#json"], "the schema's bytes");
  assert.deepEqual([...extension.commands.keys()], [], "no commands, as pi-ask-user");
  assert.deepEqual([...extension.handlers.keys()], ["resources_discover"], "the skill's path");
  // The staged Runtime carries the skill the package shipped.
  const skill = join(stage, "skills", "ask-user", "SKILL.md");
  assert.match(readFileSync(skill, "utf8"), /^---\nname: ask-user\n/);
  assert.ok(!existsSync(join(stage, "npm", "node_modules", "pi-ask-user")), "pi-ask-user is not bundled");
});
