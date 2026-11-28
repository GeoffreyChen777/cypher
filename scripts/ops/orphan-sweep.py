#!/usr/bin/env python3
"""Run the Edge orphan sweep (docs/operations/orphan-sweep.md).

Talks to the Worker's operator endpoint `/ops/orphan-sweep`, which does all
the work inside the Worker (only it reaches Durable Object storage). No
`wrangler login` needed.

    orphan-sweep.py set-secret                 # once: create + install ORPHAN_SWEEP_SECRET
    orphan-sweep.py dry-run                    # all families; prints the run id
    orphan-sweep.py report RUN_ID              # totals per family and category
    orphan-sweep.py show RUN_ID FAMILY PAGE    # one page: the listed orphans
    orphan-sweep.py delete RUN_ID              # re-verify + delete that run's orphans

Secrets are read from the environment or from env files (KEY=VALUE lines) and
never printed:

    ORPHAN_SWEEP_SECRET    --secret-file, default ~/Documents/cypher-keys/env/orphan-sweep.env
    CLOUDFLARE_API_TOKEN   --ci-env,      default ~/Documents/cypher-keys/env/cypher-ci-secrets.env
                           (only for `set-secret` and `dry-run --chat2-source cf-api`)
"""

import argparse
import json
import os
import secrets
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

EDGE = os.environ.get("EDGE_URL", "https://edge.letscypher.app")
ACCOUNT = "1489e726fc5baa8ecc7a6e1a8c8ed3f8"
CHAT_ROOM_NAMESPACE = "a7f5993fa4f043dcaa39af0bfca6fb02"
CF_API = "https://api.cloudflare.com/client/v4"
KEYS_DIR = Path.home() / "Documents" / "cypher-keys" / "env"
DEFAULT_SECRET_FILE = KEYS_DIR / "orphan-sweep.env"
DEFAULT_CI_ENV = KEYS_DIR / "cypher-ci-secrets.env"
# Delete order matters: legacy backups find their owner through the chat's
# ChatRoom, so they go before the chat2 pass empties orphaned rooms.
FAMILIES = ["legacy", "tool-blobs", "chat2"]
REPO = Path(__file__).resolve().parents[2]
USER_AGENT = "cypher-orphan-sweep/1"


def read_env_value(name, path):
    """`name` from the environment, else from a KEY=VALUE file. Never echoed."""
    if os.environ.get(name):
        return os.environ[name]
    try:
        for line in Path(path).expanduser().read_text().splitlines():
            line = line.strip()
            if line.startswith("export "):
                line = line[len("export "):].strip()
            if not line or line.startswith("#") or "=" not in line:
                continue
            key, value = line.split("=", 1)
            if key.strip() == name:
                return value.strip().strip("'\"")
    except FileNotFoundError:
        pass
    sys.exit(f"{name} is not set and not found in {path}")


def http(method, url, token, body=None, retries=3):
    data = json.dumps(body).encode() if body is not None else None
    request = urllib.request.Request(url, data=data, method=method, headers={
        "Authorization": "Bearer " + token,
        "Content-Type": "application/json",
        "User-Agent": USER_AGENT,
    })
    for attempt in range(retries):
        try:
            with urllib.request.urlopen(request, timeout=120) as response:
                return response.status, json.load(response)
        except urllib.error.HTTPError as err:
            payload = err.read().decode(errors="replace")[:500]
            if err.code >= 500 and attempt + 1 < retries:
                time.sleep(5 * (attempt + 1))
                continue
            try:
                return err.code, json.loads(payload)
            except ValueError:
                return err.code, {"error": payload}
        except urllib.error.URLError as err:
            if attempt + 1 < retries:
                time.sleep(5 * (attempt + 1))
                continue
            sys.exit(f"{method} {url.split('?')[0]}: {err.reason}")
    sys.exit("unreachable")


def sweep(token, body):
    status, answer = http("POST", f"{EDGE}/ops/orphan-sweep", token, body)
    if status == 404 and answer.get("error") == "not_found":
        sys.exit("404: the endpoint is off (ORPHAN_SWEEP_SECRET unset on the Worker, or the Worker predates the sweep)")
    if status != 200:
        sys.exit(f"sweep {body.get('mode', 'dry-run')} {body.get('family')}: HTTP {status} {answer}")
    return answer


def report(token, run_id, **params):
    query = urllib.parse.urlencode({"runId": run_id, **params})
    status, answer = http("GET", f"{EDGE}/ops/orphan-sweep/report?{query}", token)
    if status != 200:
        sys.exit(f"report: HTTP {status} {answer}")
    return answer


def fmt_bytes(n):
    for unit in ("B", "KB", "MB", "GB"):
        if n < 1024 or unit == "GB":
            return f"{n:.1f} {unit}" if unit != "B" else f"{n} B"
        n /= 1024


def print_counts(prefix, counts, reasons=None):
    parts = []
    for category in ("orphan", "pending-wipe", "unverified", "live"):
        tally = counts.get(category, {})
        parts.append(f"{category} {tally.get('count', 0)}")
    orphan = counts.get("orphan", {})
    print(f"{prefix}: " + ", ".join(parts)
          + f" | orphan bytes: DO {fmt_bytes(orphan.get('doBytes', 0))}, R2 {fmt_bytes(orphan.get('r2Bytes', 0))} in {orphan.get('r2Keys', 0)} keys")
    if reasons:
        print(f"{' ' * len(prefix)}  unverified because: " + ", ".join(f"{k} {v}" for k, v in sorted(reasons.items())))


def cf_chat_room_ids(cf_token):
    """Every ChatRoom object id with stored data (Cloudflare REST API; the
    token needs Account > Workers Scripts > Read)."""
    ids, cursor = [], None
    while True:
        query = urllib.parse.urlencode({"limit": 1000, **({"cursor": cursor} if cursor else {})})
        url = f"{CF_API}/accounts/{ACCOUNT}/workers/durable_objects/namespaces/{CHAT_ROOM_NAMESPACE}/objects?{query}"
        status, answer = http("GET", url, cf_token)
        if status != 200 or not answer.get("success", False):
            sys.exit(f"Cloudflare API: HTTP {status} {answer.get('errors', answer)}")
        ids.extend(obj["id"] for obj in answer.get("result", []) if obj.get("hasStoredData", True))
        cursor = (answer.get("result_info") or {}).get("cursor")
        if not cursor:
            return ids


def cmd_set_secret(args):
    path = Path(args.secret_file).expanduser()
    if path.exists() and not args.rotate:
        sys.exit(f"{path} exists; pass --rotate to replace the secret")
    cf_token = read_env_value("CLOUDFLARE_API_TOKEN", args.ci_env)
    value = secrets.token_hex(32)
    path.parent.mkdir(parents=True, exist_ok=True)
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as handle:
        handle.write(f"ORPHAN_SWEEP_SECRET={value}\n")
    env = {**os.environ, "CLOUDFLARE_API_TOKEN": cf_token}
    result = subprocess.run(["npx", "wrangler", "secret", "put", "ORPHAN_SWEEP_SECRET"],
                            cwd=REPO / "apps" / "edge", input=value, text=True, env=env,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    output = result.stdout.replace(value, "<secret>").replace(cf_token, "<token>")
    print(output.strip())
    if result.returncode != 0:
        sys.exit(f"wrangler secret put failed ({result.returncode}); the secret file {path} was written anyway")
    print(f"ORPHAN_SWEEP_SECRET installed on the Worker and saved to {path} (mode 600)")


def cmd_dry_run(args):
    token = read_env_value("ORPHAN_SWEEP_SECRET", args.secret_file)
    run_id = args.run_id
    families = args.family or FAMILIES
    options = {"minIdleDays": args.min_idle_days, **({"limit": args.limit} if args.limit else {})}
    for family in families:
        totals, reasons, pages = {}, {}, 0
        if family == "chat2" and args.chat2_source == "cf-api":
            ids = cf_chat_room_ids(read_env_value("CLOUDFLARE_API_TOKEN", args.ci_env))
            print(f"chat2: {len(ids)} ChatRoom objects with stored data (Cloudflare API)")
            batches = [ids[i:i + (args.limit or 25)] for i in range(0, len(ids), args.limit or 25)]
            cursor = None
            for batch in batches:
                while batch:
                    answer = sweep(token, {"family": family, "ids": batch, **options,
                                           **({"runId": run_id} if run_id else {}), **({"cursor": cursor} if cursor else {})})
                    run_id, cursor, batch = answer["runId"], answer["cursor"], answer.get("remaining", [])
                    pages += 1
                    merge(totals, reasons, answer)
        else:
            cursor = None
            while True:
                answer = sweep(token, {"family": family, **options,
                                       **({"runId": run_id} if run_id else {}), **({"cursor": cursor} if cursor else {})})
                run_id, cursor = answer["runId"], answer["cursor"]
                pages += 1
                merge(totals, reasons, answer)
                if pages % 20 == 0:
                    print_counts(f"{family} (after {pages} pages)", totals)
                if answer["done"]:
                    break
        print_counts(f"{family} ({pages} pages)", totals, reasons)
    print(f"\nrun id: {run_id}")
    print(f"next: python3 scripts/ops/orphan-sweep.py report {run_id}")


def merge(totals, reasons, answer):
    for category, tally in answer["counts"].items():
        slot = totals.setdefault(category, {"count": 0, "doBytes": 0, "r2Bytes": 0, "r2Keys": 0})
        for key in slot:
            slot[key] += tally.get(key, 0)
    for reason, n in answer.get("reasons", {}).items():
        reasons[reason] = reasons.get(reason, 0) + n


def collect_report(token, run_id):
    families, pages, deletes, cursor = {}, {}, {}, None
    while True:
        answer = report(token, run_id, **({"cursor": cursor} if cursor else {}))
        for family, data in answer["families"].items():
            slot = families.setdefault(family, {"counts": {}, "reasons": {}, "pages": 0})
            slot["pages"] += data["pages"]
            merge(slot["counts"], slot["reasons"], data)
        for family, numbers in answer["pages"].items():
            pages.setdefault(family, []).extend(numbers)
        for family, data in answer["deletes"].items():
            slot = deletes.setdefault(family, {"deleted": {"count": 0, "doBytes": 0, "r2Bytes": 0, "r2Keys": 0}, "kept": {}, "unfinished": []})
            for key in slot["deleted"]:
                slot["deleted"][key] += data["deleted"].get(key, 0)
            for reason, n in data["kept"].items():
                slot["kept"][reason] = slot["kept"].get(reason, 0) + n
            slot["unfinished"].extend(data["unfinished"])
        cursor = answer["cursor"]
        if not cursor:
            return families, {k: sorted(v) for k, v in pages.items()}, deletes


def cmd_report(args):
    token = read_env_value("ORPHAN_SWEEP_SECRET", args.secret_file)
    families, pages, deletes = collect_report(token, args.run_id)
    if args.json:
        print(json.dumps({"families": families, "pages": pages, "deletes": deletes}, indent=2))
        return
    if not families:
        sys.exit(f"no report pages for run {args.run_id}")
    for family in FAMILIES:
        if family in families:
            data = families[family]
            print_counts(f"{family} ({data['pages']} pages)", data["counts"], data["reasons"])
    for family in FAMILIES:
        if family in deletes:
            data = deletes[family]
            print(f"deleted {family}: {data['deleted']['count']} (DO {fmt_bytes(data['deleted']['doBytes'])}, "
                  f"R2 {fmt_bytes(data['deleted']['r2Bytes'])} in {data['deleted']['r2Keys']} keys); kept: {data['kept'] or 'none'}"
                  + (f"; unfinished pages {data['unfinished']}" if data["unfinished"] else ""))


def cmd_show(args):
    token = read_env_value("ORPHAN_SWEEP_SECRET", args.secret_file)
    print(json.dumps(report(token, args.run_id, family=args.family, page=str(args.page)), indent=2))


def cmd_delete(args):
    token = read_env_value("ORPHAN_SWEEP_SECRET", args.secret_file)
    families, pages, _ = collect_report(token, args.run_id)
    chosen = [f for f in FAMILIES if f in (args.family or FAMILIES)]
    for family in chosen:
        if family in families:
            print_counts(f"dry run {family}", families[family]["counts"], families[family]["reasons"])
    if not args.yes:
        typed = input(f"Delete the orphans of run {args.run_id} (re-verified first)? Type the run id: ")
        if typed.strip() != args.run_id:
            sys.exit("not confirmed; nothing deleted")
    for family in chosen:
        deleted, kept = 0, {}
        for page in pages.get(family, []):
            start = 0
            while True:
                answer = sweep(token, {"mode": "delete", "family": family, "runId": args.run_id, "page": page, "from": start})
                deleted += answer["deleted"]["count"]
                for reason, n in answer["kept"].items():
                    kept[reason] = kept.get(reason, 0) + n
                if answer["next"] is None:
                    break
                start = answer["next"]
        print(f"{family}: deleted {deleted}, kept {kept or 'none'}")
    print(f"\nverify: python3 scripts/ops/orphan-sweep.py dry-run   (expect orphan 0 in every family)")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--secret-file", default=str(DEFAULT_SECRET_FILE))
    parser.add_argument("--ci-env", default=str(DEFAULT_CI_ENV))
    sub = parser.add_subparsers(dest="command", required=True)

    p = sub.add_parser("set-secret", help="create ORPHAN_SWEEP_SECRET and install it on the Worker")
    p.add_argument("--rotate", action="store_true", help="replace an existing secret file")
    p.set_defaults(func=cmd_set_secret)

    p = sub.add_parser("dry-run", help="classify everything; deletes nothing")
    p.add_argument("--family", action="append", choices=FAMILIES)
    p.add_argument("--run-id", help="append to an existing run")
    p.add_argument("--limit", type=int, help="candidates per call (default per family)")
    p.add_argument("--min-idle-days", type=float, default=30)
    p.add_argument("--chat2-source", choices=["r2", "cf-api"], default="r2",
                   help="where ChatRoom ids come from: R2 backups (default) or the Cloudflare API object listing")
    p.set_defaults(func=cmd_dry_run)

    p = sub.add_parser("report", help="a run's totals")
    p.add_argument("run_id")
    p.add_argument("--json", action="store_true")
    p.set_defaults(func=cmd_report)

    p = sub.add_parser("show", help="one report page in full")
    p.add_argument("run_id")
    p.add_argument("family", choices=FAMILIES)
    p.add_argument("page", type=int)
    p.set_defaults(func=cmd_show)

    p = sub.add_parser("delete", help="delete a dry run's orphans after re-verifying each")
    p.add_argument("run_id")
    p.add_argument("--family", action="append", choices=FAMILIES)
    p.add_argument("--yes", action="store_true", help="skip the confirmation prompt")
    p.set_defaults(func=cmd_delete)

    args = parser.parse_args()
    args.func(args)


if __name__ == "__main__":
    main()
