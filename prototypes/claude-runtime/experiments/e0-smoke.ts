// Smoke test: init message (tools, model, mcp status), one tiny turn.
import { JsonlLog } from "../lib/log.ts";
import { Session, assistantText } from "../lib/session.ts";

const log = new JsonlLog("e0-smoke");
const s = new Session({ log });
const initP = s.waitFor((m) => m.type === "system" && (m as any).subtype === "init");
const { result } = await s.turn("Reply with exactly: hi");
const init: any = await initP;
console.log(JSON.stringify({ tools: init.tools, model: init.model, mcp: init.mcp_servers, v: init.claude_code_version, perm: init.permissionMode }));
console.log(assistantText(s), result.subtype, result.total_cost_usd, log.path);
s.close();
await s.done;
