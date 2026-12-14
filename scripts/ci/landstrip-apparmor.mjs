// Prints the one command Settings → Permissions gives a user whose Ubuntu restricts unprivileged
// user namespaces (pi-runtime/policy/sandbox-host.ts apparmorCommand): a scoped AppArmor profile
// with the userns rule for the Landstrip binary at the given path. The Linux release builds run it
// for the Landstrip they stage, so the staged suites are sandboxed the way users are
// (docs/development/linux-userns-sandbox.md). Exits 1 when the path can't be named safely.
//
//   node scripts/ci/landstrip-apparmor.mjs <absolute path of the landstrip binary>
import { apparmorCommand } from "../../pi-runtime/policy/sandbox-host.ts";

const binary = process.argv[2];
const command = binary ? apparmorCommand(binary) : undefined;
if (!command) {
  console.error(`no scoped AppArmor command for ${JSON.stringify(binary)}`);
  process.exit(1);
}
console.log(command);
