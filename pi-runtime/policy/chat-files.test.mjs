// The permission system's per-chat files, one table for the Runtime that writes them and the
// engine that deletes them with the chat (protocol/vectors/permission-chat-files-v1.json;
// crates/engine/src/pi/permissions.rs `chat_files`, pinned by `chat_files_follow_the_shared_table`).
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { denialsFile } from "./denials.ts";
import { ledgerFile, taintFile } from "./ledger.ts";
import { levelFile } from "./level.ts";

const table = JSON.parse(readFileSync(new URL("../../protocol/vectors/permission-chat-files-v1.json", import.meta.url), "utf8"));
const writers = { ledgerFile, taintFile, denialsFile, levelFile };

test("every per-chat permission file is where the shared table says, under the shared name rule", () => {
  const agentDir = "/agent";
  assert.deepEqual(Object.keys(writers).sort(), table.files.map((row) => row.writer).sort(), "one row per writer");
  assert.ok(table.names.length >= 6);
  for (const row of table.files) {
    const write = writers[row.writer];
    for (const name of table.names) {
      assert.equal(write(agentDir, name.chatId), join(agentDir, table.root, row.dir, `${name.file}${row.ext}`), `${row.writer}(${JSON.stringify(name.chatId)})`);
    }
    assert.equal(write(agentDir, undefined), undefined, "no chat, no file");
  }
});
