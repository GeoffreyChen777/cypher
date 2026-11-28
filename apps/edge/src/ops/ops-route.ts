/**
 * Operator routes (docs/operations/orphan-sweep.md), served before bearer
 * auth because they carry their own secret, not a user's JWT:
 *
 *   POST /ops/orphan-sweep          dry run (default) or delete, one page
 *   GET  /ops/orphan-sweep/report   a run's pages summed
 *
 * Off unless the `ORPHAN_SWEEP_SECRET` Worker secret is set (at least
 * MIN_SECRET_LENGTH characters): then every path here answers 404, exactly
 * like an unknown route. With it set, a request must present it as
 * `authorization: Bearer <secret>`, compared in constant time.
 */
import { json } from "../env";
import type { RouteContext } from "../router";
import { MIN_SECRET_LENGTH, secretMatches } from "./orphan-sweep-core";
import { readReport, runSweep, type SweepDeps } from "./orphan-sweep";

export const ORPHAN_SWEEP_PATH = "/ops/orphan-sweep";
export const ORPHAN_SWEEP_REPORT_PATH = "/ops/orphan-sweep/report";
const MAX_BODY_BYTES = 256 * 1024;

export const handleOpsRoute = async (
  { request, env, url }: RouteContext,
  deps?: SweepDeps
): Promise<Response | undefined> => {
  if (url.pathname !== ORPHAN_SWEEP_PATH && url.pathname !== ORPHAN_SWEEP_REPORT_PATH) return undefined;
  const secret = env.ORPHAN_SWEEP_SECRET;
  if (!secret || secret.length < MIN_SECRET_LENGTH) return json({ error: "not_found" }, 404);
  const header = request.headers.get("authorization") ?? "";
  const given = header.startsWith("Bearer ") ? header.slice("Bearer ".length) : "";
  if (!(await secretMatches(given, secret))) return json({ error: "unauthorized" }, 401);

  if (url.pathname === ORPHAN_SWEEP_REPORT_PATH) {
    if (request.method !== "GET") return json({ error: "method not allowed" }, 405);
    return readReport(url, env);
  }
  if (request.method !== "POST") return json({ error: "method not allowed" }, 405);
  const declared = Number(request.headers.get("content-length") ?? "0");
  if (declared > MAX_BODY_BYTES) return json({ error: "too_large" }, 413);
  let body: Record<string, unknown> = {};
  try {
    const parsed: unknown = await request.json();
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) body = parsed as Record<string, unknown>;
  } catch {
    // Malformed: an empty body, which is a dry run once a family is named —
    // and without one, a 400 that does nothing.
  }
  return runSweep(body, env, deps);
};
