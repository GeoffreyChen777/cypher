// The canary check (docs/design/e2e-chats.md §14.3): dump every Durable
// Object and R2 object of a local canary Edge and search it for canary
// strings, raw, inside base64, and inside the Loro docs the chat rooms hold.
//
//   npm run dev:canary                      # the canary Edge on 127.0.0.1:27650
//   node scripts/canary-scan.mjs --url http://127.0.0.1:27650 [--out dump.json] CANARY-1 CANARY-2 …
//   node scripts/canary-scan.mjs --file dump.json CANARY-1 …
//
// Run from apps/edge (loro-crdt resolves from here). Prints one JSON report
// ({ hits, scanned }) and exits 1 when any canary was found, 2 on a usage or
// fetch error. TEST ONLY: the dump route exists only in the canary Worker
// (test/canary/canary-worker.ts), never in the production Edge.
import { readFileSync, writeFileSync } from "node:fs";
import { LoroDoc } from "loro-crdt";
import { scanDump } from "../test/canary/canary-scan-core.ts";

const args = process.argv.slice(2);
const option = (name) => {
  const i = args.indexOf(name);
  if (i < 0) return undefined;
  const value = args[i + 1];
  args.splice(i, 2);
  return value;
};
const url = option("--url");
const file = option("--file");
const out = option("--out");
const needles = args;
if ((!url && !file) || needles.length === 0) {
  console.error("usage: node scripts/canary-scan.mjs (--url <canary edge> | --file <dump.json>) [--out dump.json] NEEDLE…");
  process.exit(2);
}

let dump;
try {
  if (file) dump = JSON.parse(readFileSync(file, "utf8"));
  else {
    const response = await fetch(`${url.replace(/\/$/, "")}/__canary/dump`);
    if (!response.ok) throw new Error(`dump: status ${response.status} ${await response.text()}`);
    dump = await response.json();
  }
} catch (err) {
  console.error(String(err));
  process.exit(2);
}
if (out) writeFileSync(out, JSON.stringify(dump));

/** A room's checkpoint and rows imported into one Loro doc, as JSON text. */
const loroDocs = (parts) => {
  const doc = new LoroDoc();
  let imported = false;
  for (const bytes of parts) {
    // Envelopes ("CYE1") are ciphertext: nothing for Loro.
    if (bytes[0] === 0x43 && bytes[1] === 0x59 && bytes[2] === 0x45 && bytes[3] === 0x31) continue;
    try {
      doc.import(bytes);
      imported = true;
    } catch {
      /* not a Loro update or snapshot */
    }
  }
  return imported ? JSON.stringify(doc.toJSON()) : undefined;
};

const hits = scanDump(dump, needles, loroDocs);
const scanned = {
  durableObjects: dump.durableObjects.length,
  byClass: Object.fromEntries(
    Object.entries(
      dump.durableObjects.reduce((acc, room) => ({ ...acc, [room.className]: (acc[room.className] ?? 0) + 1 }), {})
    )
  ),
  r2Objects: dump.r2.length,
  needles: needles.length
};
console.log(JSON.stringify({ hits, scanned }, null, 2));
process.exit(hits.length > 0 ? 1 : 0);
