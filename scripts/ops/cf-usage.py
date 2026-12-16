#!/usr/bin/env python3
"""Cloudflare usage against the Workers Paid allowances, for this billing cycle.

Answers one question: is any meter heading for an overage before the cycle
closes? Every figure is read from the account, not estimated, and the billing
cycle is read from the subscription rather than assumed to be a calendar month.

    CLOUDFLARE_API_TOKEN=... python3 scripts/ops/cf-usage.py [--json] [--fail-at 80] [--daily-check]

The token (`CLOUDFLARE_API_TOKEN`, or `CLOUDFLARE_OBSERVE_API_TOKEN` as
fallback) needs Account Analytics Read; reading the cycle boundaries also needs
Billing Read, and without it the script falls back to a calendar month and says
so. Exits non-zero when a meter is projected at or above `--fail-at` percent, or
with `--daily-check` when any Durable Object class spiked above its prior 7-day
median, so it can run as a scheduled guard.

Durable Object requests are the subtle one. The analytics API counts every
inbound WebSocket message as an invocation, while billing folds them 20:1, so
the dashboard figure overstates the bill. This reports the BILLED figure:

    billable = http + alarm + hibernation / 20
"""
import argparse
import datetime
import json
import os
import statistics
import sys
import time
import urllib.error
import urllib.request

ACCOUNT = "1489e726fc5baa8ecc7a6e1a8c8ed3f8"
API = "https://api.cloudflare.com/client/v4"
WS_MESSAGES_PER_REQUEST = 20

# Known cypher-edge Durable Object namespaces (docs/design/do-cost.md).
# Unknown namespace IDs fall back to their raw ID.
DO_NAMESPACES = {
    "94b9ece650784a6082d7e6daa438b84b": "RegistryRoom",
    "a7f5993fa4f043dcaa39af0bfca6fb02": "ChatRoom",
    "cb92d0b5167b47b29635a2c6e200df6e": "DeviceRoom",
    "35e11edafd074276a00c01345ae7ce03": "TrustRoom",
    "79fea7aba6ba42ebb45fd52cca35095b": "BotRoom",
    "ac4e947b24634487893dbf8c3676d753": "PushDevice",
}

# Workers Paid inclusions. R2 storage is the standalone R2 free tier.
ALLOWANCES = [
    # (label, key, included, unit)
    ("DO requests (billed)", "do_requests", 1_000_000, ""),
    ("DO rows written", "do_rows_written", 50_000_000, ""),
    ("DO rows read", "do_rows_read", 25_000_000_000, ""),
    ("DO duration", "do_gbs", 400_000, " GB-s"),
    ("Workers requests", "worker_requests", 10_000_000, ""),
    ("R2 storage", "r2_storage_gb", 10, " GB"),
    ("R2 class A ops", "r2_class_a", 1_000_000, ""),
    ("R2 class B ops", "r2_class_b", 10_000_000, ""),
]
R2_CLASS_A = {"PutObject", "ListObjects", "PutBucket", "CopyObject", "DeleteObject", "CreateBucket"}


def resolve_token(env=None):
    """Read CLOUDFLARE_API_TOKEN, falling back to CLOUDFLARE_OBSERVE_API_TOKEN."""
    source = os.environ if env is None else env
    for key in ("CLOUDFLARE_API_TOKEN", "CLOUDFLARE_OBSERVE_API_TOKEN"):
        value = source.get(key, "").strip()
        if value:
            return value
    return ""


def billed_requests(by_type):
    """Fold inbound WebSocket messages 20:1 to match Cloudflare DO billing."""
    return (
        by_type.get("http", 0)
        + by_type.get("alarm", 0)
        + by_type.get("hibernation", 0) / WS_MESSAGES_PER_REQUEST
    )


def namespace_label(namespace_id, namespaces=None):
    mapping = DO_NAMESPACES if namespaces is None else namespaces
    return mapping.get(namespace_id, namespace_id)


def daily_window(utc_today=None):
    """Return (window_start, yesterday, prior_7_days) for the last 8 completed UTC days."""
    if utc_today is None:
        utc_today = datetime.datetime.now(datetime.timezone.utc).date()
    yesterday = utc_today - datetime.timedelta(days=1)
    prior_days = [yesterday - datetime.timedelta(days=offset) for offset in range(7, 0, -1)]
    return prior_days[0], yesterday, prior_days


def evaluate_daily_anomalies(
    groups,
    utc_today=None,
    spike_factor=2.0,
    spike_floor=1000.0,
    namespaces=None,
):
    """Evaluate yesterday's per-class billed DO requests against the prior 7-day median.

    Missing days within the 8-day UTC window count as 0 billed requests. A class
    flags as a spike when yesterday >= spike_floor AND yesterday > spike_factor * median.
    """
    _, yesterday, prior_days = daily_window(utc_today)
    yesterday_str = str(yesterday)
    prior_strs = [str(day) for day in prior_days]
    valid_dates = set(prior_strs) | {yesterday_str}

    by_namespace = {}
    for group in groups or ():
        dims = group.get("dimensions") or {}
        date_str = dims.get("date")
        ns_id = dims.get("namespaceId")
        req_type = dims.get("type")
        if date_str not in valid_dates or not ns_id or not req_type:
            continue
        requests = (group.get("sum") or {}).get("requests") or 0
        bucket = by_namespace.setdefault(ns_id, {}).setdefault(
            date_str, {"http": 0, "alarm": 0, "hibernation": 0}
        )
        bucket[req_type] = bucket.get(req_type, 0) + requests

    classes = []
    for ns_id, by_date in by_namespace.items():
        y_raw = by_date.get(yesterday_str, {"http": 0, "alarm": 0, "hibernation": 0})
        y_billed = billed_requests(y_raw)
        prior_billed = [billed_requests(by_date.get(day, {})) for day in prior_strs]
        baseline_median = statistics.median(prior_billed)
        is_spike = y_billed >= spike_floor and y_billed > spike_factor * baseline_median
        ratio = round(y_billed / baseline_median, 2) if baseline_median > 0 else None
        classes.append({
            "class": namespace_label(ns_id, namespaces),
            "namespace_id": ns_id,
            "yesterday_billed": round(y_billed, 2),
            "yesterday_raw": {
                "http": y_raw.get("http", 0),
                "alarm": y_raw.get("alarm", 0),
                "hibernation": y_raw.get("hibernation", 0),
            },
            "baseline_median_billed": round(baseline_median, 2),
            "prior_7d_billed": [round(val, 2) for val in prior_billed],
            "ratio": ratio,
            "spike": is_spike,
        })

    classes.sort(key=lambda item: (-item["yesterday_billed"], item["class"]))
    anomalies = [item["class"] for item in classes if item["spike"]]
    return {
        "yesterday": yesterday_str,
        "baseline_start": prior_strs[0],
        "baseline_end": prior_strs[-1],
        "spike_factor": spike_factor,
        "spike_floor": spike_floor,
        "anomalies": anomalies,
        "classes": classes,
    }


def collect_daily_do(token, utc_today=None):
    """Query daily per-class DO invocations for the last 8 completed UTC days."""
    window_start, yesterday, _ = daily_window(utc_today)
    query = (
        "query($a:String!,$s:Date!,$e:Date!){viewer{accounts(filter:{accountTag:$a}){"
        "durableObjectsInvocationsAdaptiveGroups(limit:5000,filter:{date_geq:$s,date_leq:$e})"
        "{sum{requests}dimensions{date namespaceId type}}}}}"
    )
    groups = graphql(token, query, {"a": ACCOUNT, "s": str(window_start), "e": str(yesterday)})
    if groups is None:
        return None
    return groups.get("durableObjectsInvocationsAdaptiveGroups") or []


def format_daily_table(daily_report):
    lines = [
        f"Daily DO billed requests (UTC {daily_report['yesterday']} vs "
        f"{daily_report['baseline_start']}..{daily_report['baseline_end']} median; "
        f"spike >= {daily_report['spike_floor']:,.0f} and > {daily_report['spike_factor']}x):"
    ]
    if not daily_report["classes"]:
        lines.append("  (no Durable Object invocations recorded in window)")
        return "\n".join(lines)
    lines.append(f"  {'class':34}{'yesterday':>12}{'7d median':>12}{'ratio':>9}  status")
    for item in daily_report["classes"]:
        ratio = (
            f"{item['ratio']:.2f}x"
            if item["ratio"] is not None
            else ("new" if item["yesterday_billed"] > 0 else "-")
        )
        status = "SPIKE" if item["spike"] else "ok"
        lines.append(
            f"  {item['class']:34}{item['yesterday_billed']:>12,.0f}"
            f"{item['baseline_median_billed']:>12,.0f}{ratio:>9}  {status}"
        )
    if daily_report["anomalies"]:
        lines.append(f"  Anomalies detected: {', '.join(daily_report['anomalies'])}")
    return "\n".join(lines)


def call(token, url, body=None):
    request = urllib.request.Request(
        url,
        data=json.dumps(body).encode() if body else None,
        headers={"Authorization": "Bearer " + token, "Content-Type": "application/json"},
    )
    for attempt in range(4):
        try:
            return json.load(urllib.request.urlopen(request, timeout=60))
        except urllib.error.HTTPError as err:
            if err.code == 429:
                time.sleep(10 * (attempt + 1))
                continue
            return {"errors": [{"code": err.code, "message": err.read().decode()[:200]}]}
        except (urllib.error.URLError, TimeoutError, OSError) as err:
            return {"errors": [{"message": str(err)[:200]}]}
    return {"errors": [{"message": "rate limited"}]}


def graphql(token, query, variables):
    body = call(token, API + "/graphql", {"query": query, "variables": variables})
    if body.get("errors"):
        return None
    accounts = (body.get("data") or {}).get("viewer", {}).get("accounts") or []
    return accounts[0] if accounts else None


def cycle(token):
    """The Workers Paid period, or a calendar month when Billing Read is absent."""
    body = call(token, f"{API}/accounts/{ACCOUNT}/subscriptions")
    for sub in body.get("result") or []:
        if str(sub.get("rate_plan", {}).get("id", "")).startswith("workers"):
            start, end = sub.get("current_period_start"), sub.get("current_period_end")
            if start and end:
                return datetime.date.fromisoformat(start[:10]), datetime.date.fromisoformat(end[:10]), True
    today = datetime.date.today()
    start = today.replace(day=1)
    end = (start + datetime.timedelta(days=32)).replace(day=1)
    return start, end, False


def collect(token, start, today):
    variables = {"a": ACCOUNT, "s": str(start), "e": str(today)}
    window = "filter:{date_geq:$s,date_leq:$e}"

    def query(key, fields, dims):
        return (
            "query($a:String!,$s:Date!,$e:Date!){viewer{accounts(filter:{accountTag:$a}){"
            f"{key}(limit:2000,{window}){{{fields}dimensions{{{dims}}}}}}}}}}}"
        )

    usage = dict.fromkeys((k for _, k, _, _ in ALLOWANCES), 0.0)
    detail = {}

    groups = graphql(token, query("durableObjectsInvocationsAdaptiveGroups", "sum{requests}", "namespaceId type"), variables)
    if groups is None:
        return None, None
    by_type = {"http": 0, "alarm": 0, "hibernation": 0}
    for group in groups["durableObjectsInvocationsAdaptiveGroups"]:
        by_type[group["dimensions"]["type"]] = by_type.get(group["dimensions"]["type"], 0) + group["sum"]["requests"]
    usage["do_requests"] = billed_requests(by_type)
    detail["do_invocations_raw"] = by_type
    time.sleep(3)

    groups = graphql(token, query("durableObjectsPeriodicGroups", "sum{activeTime rowsWritten rowsRead}", "namespaceId"), variables)
    if groups:
        rows = groups["durableObjectsPeriodicGroups"]
        usage["do_rows_written"] = sum(g["sum"]["rowsWritten"] for g in rows)
        usage["do_rows_read"] = sum(g["sum"]["rowsRead"] for g in rows)
        usage["do_gbs"] = sum(g["sum"]["activeTime"] for g in rows) / 1e6 * 0.125
    time.sleep(3)

    groups = graphql(token, query("workersInvocationsAdaptive", "sum{requests}", "scriptName"), variables)
    if groups:
        usage["worker_requests"] = sum(g["sum"]["requests"] for g in groups["workersInvocationsAdaptive"])
    time.sleep(3)

    groups = graphql(token, query("r2OperationsAdaptiveGroups", "sum{requests}", "bucketName actionType"), variables)
    if groups:
        rows = groups["r2OperationsAdaptiveGroups"]
        usage["r2_class_a"] = sum(g["sum"]["requests"] for g in rows if g["dimensions"]["actionType"] in R2_CLASS_A)
        usage["r2_class_b"] = sum(g["sum"]["requests"] for g in rows if g["dimensions"]["actionType"] not in R2_CLASS_A)
    time.sleep(3)

    # Storage is a level, not an accumulation. Taking `max` across the whole
    # cycle would report a peak that has since been deleted, so read the most
    # recent day present and use that as the current level.
    recent = {"a": ACCOUNT, "s": str(max(start, today - datetime.timedelta(days=4))), "e": str(today)}
    groups = graphql(token, query("r2StorageAdaptiveGroups", "max{payloadSize metadataSize}", "bucketName date"), recent)
    if groups:
        rows = groups["r2StorageAdaptiveGroups"]
        # The newest date is often still aggregating and reports nothing, so
        # fall back to the newest day that actually carries bytes. Reporting a
        # partial day as "0 GB" would hide a full bucket.
        totals = {}
        for group in rows:
            date = group["dimensions"]["date"]
            totals[date] = totals.get(date, 0) + group["max"]["payloadSize"] + group["max"]["metadataSize"]
        latest = max((d for d, size in totals.items() if size > 0), default=None)
        current = [g for g in rows if g["dimensions"]["date"] == latest]
        usage["r2_storage_gb"] = totals.get(latest, 0) / 1e9
        detail["r2_as_of"] = latest
        detail["r2_by_bucket"] = {
            g["dimensions"]["bucketName"]: round((g["max"]["payloadSize"] + g["max"]["metadataSize"]) / 1e9, 4)
            for g in current
            if g["max"]["payloadSize"]
        }
    return usage, detail


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--fail-at", type=float, default=80.0,
                        help="exit non-zero when a meter is projected at or above this percent")
    parser.add_argument("--daily-check", action="store_true",
                        help="also check yesterday's per-class DO billed requests against the prior 7-day median")
    parser.add_argument("--spike-factor", type=float, default=2.0,
                        help="multiplier above the prior 7-day median that flags a daily spike (default: 2.0)")
    parser.add_argument("--spike-floor", type=float, default=1000.0,
                        help="minimum yesterday billed requests required to flag a daily spike (default: 1000)")
    args = parser.parse_args()
    token = resolve_token()
    if not token:
        print(
            "Set CLOUDFLARE_API_TOKEN or CLOUDFLARE_OBSERVE_API_TOKEN "
            "(Account Analytics Read; Billing Read for exact cycle dates)",
            file=sys.stderr,
        )
        return 2

    start, end, exact = cycle(token)
    today = datetime.date.today()
    elapsed = max((today - start).days, 1)
    total = max((end - start).days, 1)
    usage, detail = collect(token, start, today)
    if usage is None:
        print("Analytics query failed; is the token missing Account Analytics Read?", file=sys.stderr)
        return 2

    daily_report = None
    if args.daily_check:
        time.sleep(3)
        utc_today = datetime.datetime.now(datetime.timezone.utc).date()
        daily_groups = collect_daily_do(token, utc_today=utc_today)
        if daily_groups is None:
            print("Daily DO analytics query failed; is the token missing Account Analytics Read?", file=sys.stderr)
            return 2
        daily_report = evaluate_daily_anomalies(
            daily_groups,
            utc_today=utc_today,
            spike_factor=args.spike_factor,
            spike_floor=args.spike_floor,
        )

    report, worst = [], 0.0
    for label, key, included, unit in ALLOWANCES:
        used = usage[key]
        # Storage is a level, not an accumulation: it does not scale with time.
        projected = used if "storage" in key else used * total / elapsed
        percent = 100 * projected / included
        worst = max(worst, percent)
        report.append({"meter": label, "key": key, "used": used, "included": included,
                       "projected": projected, "percent_projected": percent, "unit": unit})

    if args.json:
        payload = {
            "cycle_start": str(start), "cycle_end": str(end),
            "cycle_from_subscription": exact, "day": elapsed, "days": total,
            "meters": report, "detail": detail,
            "worst_percent": worst,
        }
        if daily_report is not None:
            payload["daily_check"] = daily_report
        print(json.dumps(payload, indent=2))
    else:
        source = "subscription" if exact else "calendar month (no Billing Read)"
        print(f"\nCycle {start} -> {end} ({source}), day {elapsed} of {total}\n")
        print(f"{'meter':24}{'used':>16}{'included':>16}{'projected':>16}{'% of cap':>10}  risk")
        for row in report:
            risk = "OVER" if row["percent_projected"] >= 100 else (
                "HIGH" if row["percent_projected"] >= args.fail_at else (
                    "watch" if row["percent_projected"] >= 50 else "ok"))
            print(f"{row['meter']:24}{row['used']:>16,.0f}{row['included']:>16,}"
                  f"{row['projected']:>16,.0f}{row['percent_projected']:>9.1f}%  {risk}")
        raw = detail.get("do_invocations_raw", {})
        if raw:
            print(f"\nDO invocations as the dashboard shows them: "
                  f"http={raw.get('http', 0):,} alarm={raw.get('alarm', 0):,} "
                  f"ws_messages={raw.get('hibernation', 0):,}")
            print(f"  billed = http + alarm + ws/{WS_MESSAGES_PER_REQUEST} = {usage['do_requests']:,.0f}")
        if detail.get("r2_by_bucket"):
            print(f"\nR2 storage by bucket (GB), as of {detail.get('r2_as_of', 'latest')}:")
            for name, size in sorted(detail["r2_by_bucket"].items(), key=lambda kv: -kv[1]):
                print(f"  {name:32}{size:>9.3f}")
        if daily_report is not None:
            print(f"\n{format_daily_table(daily_report)}")
        print()
    failed = worst >= args.fail_at or bool(daily_report and daily_report["anomalies"])
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
