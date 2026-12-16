#!/usr/bin/env python3
"""Pure-Python unit tests for scripts/ops/cf-usage.py (zero network calls)."""
import contextlib
import datetime
import importlib.util
import io
import json
from pathlib import Path
import sys
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/ops/cf-usage.py"


def load_module():
    spec = importlib.util.spec_from_file_location("cf_usage", SCRIPT)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


cf_usage = load_module()

# Known namespace IDs from cf_usage.DO_NAMESPACES
NS_REGISTRY = "94b9ece650784a6082d7e6daa438b84b"
NS_CHAT = "a7f5993fa4f043dcaa39af0bfca6fb02"
NS_DEVICE = "cb92d0b5167b47b29635a2c6e200df6e"
NS_TRUST = "35e11edafd074276a00c01345ae7ce03"
NS_BOT = "79fea7aba6ba42ebb45fd52cca35095b"
NS_PUSH = "ac4e947b24634487893dbf8c3676d753"


def make_group(date_str, ns_id, req_type, requests):
    return {
        "dimensions": {"date": date_str, "namespaceId": ns_id, "type": req_type},
        "sum": {"requests": requests},
    }


class CfUsageDailyCheckTests(unittest.TestCase):
    TODAY = datetime.date(2026, 12, 16)
    YESTERDAY = "2026-12-15"
    PRIOR_7 = [
        "2026-12-08",
        "2026-12-09",
        "2026-12-10",
        "2026-12-11",
        "2026-12-12",
        "2026-12-13",
        "2026-12-14",
    ]

    def test_daily_window_covers_8_completed_utc_days(self):
        start, yesterday, prior = cf_usage.daily_window(datetime.date(2026, 3, 2))
        self.assertEqual(yesterday, datetime.date(2026, 3, 1))
        self.assertEqual(start, datetime.date(2026, 2, 22))
        self.assertEqual(len(prior), 7)
        self.assertEqual(prior[-1], datetime.date(2026, 2, 28))

    def test_billed_requests_folds_hibernation_20_to_1(self):
        self.assertEqual(
            cf_usage.billed_requests({"http": 1000, "alarm": 250, "hibernation": 40_000}),
            3250.0,
        )
        self.assertEqual(cf_usage.billed_requests({}), 0.0)
        self.assertAlmostEqual(cf_usage.billed_requests({"hibernation": 25}), 1.25)

    def test_namespace_mapping_and_raw_id_fallback(self):
        expected = {
            NS_REGISTRY: "RegistryRoom",
            NS_CHAT: "ChatRoom",
            NS_DEVICE: "DeviceRoom",
            NS_TRUST: "TrustRoom",
            NS_BOT: "BotRoom",
            NS_PUSH: "PushDevice",
        }
        for ns_id, name in expected.items():
            self.assertEqual(cf_usage.namespace_label(ns_id), name)
        self.assertEqual(cf_usage.namespace_label("deadbeef12345678"), "deadbeef12345678")

    def test_token_resolution_prefers_api_token_with_observe_fallback(self):
        self.assertEqual(
            cf_usage.resolve_token({"CLOUDFLARE_API_TOKEN": " primary ", "CLOUDFLARE_OBSERVE_API_TOKEN": "obs"}),
            "primary",
        )
        self.assertEqual(
            cf_usage.resolve_token({"CLOUDFLARE_API_TOKEN": "   ", "CLOUDFLARE_OBSERVE_API_TOKEN": " obs "}),
            "obs",
        )
        self.assertEqual(cf_usage.resolve_token({"CLOUDFLARE_OBSERVE_API_TOKEN": "obs"}), "obs")
        self.assertEqual(cf_usage.resolve_token({}), "")

    def test_median_baseline_and_billed_math_detects_real_spike(self):
        groups = []
        # RegistryRoom: steady ~1500 billed/day (1000 http + 100 alarm + 8000 ws/20 = 1500),
        # with one huge outlier day in prior 7 that median ignores; yesterday spikes to 3100.
        for i, day in enumerate(self.PRIOR_7):
            http = 50_000 if i == 2 else 1000
            groups.extend([
                make_group(day, NS_REGISTRY, "http", http),
                make_group(day, NS_REGISTRY, "alarm", 100),
                make_group(day, NS_REGISTRY, "hibernation", 8000),
            ])
        groups.extend([
            make_group(self.YESTERDAY, NS_REGISTRY, "http", 2000),
            make_group(self.YESTERDAY, NS_REGISTRY, "alarm", 100),
            make_group(self.YESTERDAY, NS_REGISTRY, "hibernation", 20_000),  # +1000 -> 3100 total
        ])
        # Out-of-window rows must be ignored.
        groups.append(make_group("2026-12-07", NS_REGISTRY, "http", 999_999))
        groups.append(make_group("2026-12-16", NS_REGISTRY, "http", 999_999))

        report = cf_usage.evaluate_daily_anomalies(groups, utc_today=self.TODAY)
        self.assertEqual(report["yesterday"], self.YESTERDAY)
        self.assertEqual(report["baseline_start"], "2026-12-08")
        self.assertEqual(report["baseline_end"], "2026-12-14")
        self.assertEqual(report["anomalies"], ["RegistryRoom"])
        item = report["classes"][0]
        self.assertEqual(item["class"], "RegistryRoom")
        self.assertEqual(item["yesterday_billed"], 3100.0)
        self.assertEqual(item["baseline_median_billed"], 1500.0)
        self.assertAlmostEqual(item["ratio"], 2.07)
        self.assertTrue(item["spike"])

    def test_floor_and_factor_boundaries(self):
        # Class A: yesterday == floor (1000) and > 2.0 * median (499) -> SPIKE
        # Class B: yesterday < floor (999) even though > 2.0 * median (100) -> ok
        # Class C: yesterday >= floor (2000) and == 2.0 * median (1000) -> ok (strict >)
        # Class D: yesterday >= floor (2000.5) and > 2.0 * median (1000) -> SPIKE
        groups = []
        for day in self.PRIOR_7:
            groups.append(make_group(day, NS_TRUST, "http", 499))
            groups.append(make_group(day, NS_PUSH, "http", 100))
            groups.append(make_group(day, NS_BOT, "http", 1000))
            groups.append(make_group(day, NS_DEVICE, "http", 1000))
        groups.append(make_group(self.YESTERDAY, NS_TRUST, "http", 1000))
        groups.append(make_group(self.YESTERDAY, NS_PUSH, "http", 999))
        groups.append(make_group(self.YESTERDAY, NS_BOT, "http", 2000))
        groups.append(make_group(self.YESTERDAY, NS_DEVICE, "http", 2000))
        groups.append(make_group(self.YESTERDAY, NS_DEVICE, "hibernation", 10))  # +0.5 -> 2000.5

        report = cf_usage.evaluate_daily_anomalies(
            groups, utc_today=self.TODAY, spike_factor=2.0, spike_floor=1000.0
        )
        by_class = {c["class"]: c for c in report["classes"]}
        self.assertTrue(by_class["TrustRoom"]["spike"])
        self.assertFalse(by_class["PushDevice"]["spike"])
        self.assertFalse(by_class["BotRoom"]["spike"])
        self.assertTrue(by_class["DeviceRoom"]["spike"])
        self.assertEqual(set(report["anomalies"]), {"TrustRoom", "DeviceRoom"})

    def test_missing_days_and_unknown_namespace_fallback(self):
        unknown_quiet = "0000111122223333"
        unknown_spike = "ffffeeeeddddcccc"
        groups = [
            # ChatRoom present on 5 of 7 prior days (2 missing days count as 0 -> median 1200).
            *(make_group(day, NS_CHAT, "http", 1200) for day in self.PRIOR_7[2:]),
            make_group(self.YESTERDAY, NS_CHAT, "http", 2000),  # 2000 <= 2*1200 -> ok
            # Unknown namespace with NO prior days, yesterday below floor -> ok.
            make_group(self.YESTERDAY, unknown_quiet, "http", 500),
            # Unknown namespace with NO prior days, yesterday at floor -> SPIKE (ratio None).
            make_group(self.YESTERDAY, unknown_spike, "http", 1000),
            # Class with prior activity but missing yesterday -> yesterday=0 -> ok.
            make_group(self.PRIOR_7[0], NS_BOT, "http", 5000),
        ]

        report = cf_usage.evaluate_daily_anomalies(groups, utc_today=self.TODAY)
        by_class = {c["class"]: c for c in report["classes"]}
        self.assertEqual(by_class["ChatRoom"]["baseline_median_billed"], 1200.0)
        self.assertEqual(by_class["ChatRoom"]["prior_7d_billed"], [0.0, 0.0, 1200.0, 1200.0, 1200.0, 1200.0, 1200.0])
        self.assertFalse(by_class["ChatRoom"]["spike"])

        self.assertEqual(by_class[unknown_quiet]["baseline_median_billed"], 0.0)
        self.assertIsNone(by_class[unknown_quiet]["ratio"])
        self.assertFalse(by_class[unknown_quiet]["spike"])

        self.assertEqual(by_class[unknown_spike]["baseline_median_billed"], 0.0)
        self.assertIsNone(by_class[unknown_spike]["ratio"])
        self.assertTrue(by_class[unknown_spike]["spike"])

        self.assertEqual(by_class["BotRoom"]["yesterday_billed"], 0.0)
        self.assertFalse(by_class["BotRoom"]["spike"])

        self.assertEqual(report["anomalies"], [unknown_spike])
        # Strict JSON (no NaN/Infinity).
        serialized = json.dumps(report, allow_nan=False)
        self.assertIn(unknown_spike, serialized)
        table = cf_usage.format_daily_table(report)
        self.assertIn("SPIKE", table)
        self.assertIn(unknown_spike, table)
        self.assertIn("new", table)

    def test_empty_groups_produces_clean_report(self):
        report = cf_usage.evaluate_daily_anomalies([], utc_today=self.TODAY)
        self.assertEqual(report["classes"], [])
        self.assertEqual(report["anomalies"], [])
        self.assertIn("no Durable Object invocations", cf_usage.format_daily_table(report))

    def test_main_daily_check_exit_codes_and_json_output(self):
        fake_usage = {k: 0.0 for _, k, _, _ in cf_usage.ALLOWANCES}
        fake_usage["do_requests"] = 100_000.0
        fake_detail = {"do_invocations_raw": {"http": 100_000, "alarm": 0, "hibernation": 0}}
        spike_groups = [
            *(make_group(day, NS_TRUST, "http", 1000) for day in self.PRIOR_7),
            make_group(self.YESTERDAY, NS_TRUST, "http", 2500),
        ]
        ok_groups = [
            *(make_group(day, NS_TRUST, "http", 1000) for day in self.PRIOR_7),
            make_group(self.YESTERDAY, NS_TRUST, "http", 1200),
        ]

        def run_main(argv, daily_groups, env_vars):
            out, err = io.StringIO(), io.StringIO()
            with (
                mock.patch.object(sys, "argv", ["cf-usage.py", *argv]),
                mock.patch.dict(cf_usage.os.environ, env_vars, clear=True),
                mock.patch.object(cf_usage, "cycle", return_value=(datetime.date(2026, 12, 1), datetime.date(2027, 1, 1), True)),
                mock.patch.object(cf_usage, "collect", return_value=(fake_usage, fake_detail)),
                mock.patch.object(cf_usage, "collect_daily_do", return_value=daily_groups),
                mock.patch.object(cf_usage, "daily_window", return_value=(datetime.date(2026, 12, 8), datetime.date(2026, 12, 15), [datetime.date.fromisoformat(d) for d in self.PRIOR_7])),
                mock.patch.object(cf_usage.time, "sleep"),
                contextlib.redirect_stdout(out),
                contextlib.redirect_stderr(err),
            ):
                code = cf_usage.main()
            return code, out.getvalue(), err.getvalue()

        # Missing token -> exit 2.
        code, _, err = run_main(["--daily-check"], ok_groups, {})
        self.assertEqual(code, 2)
        self.assertIn("CLOUDFLARE_OBSERVE_API_TOKEN", err)

        # Fallback token + healthy daily check -> exit 0, JSON includes daily_check.
        code, out, _ = run_main(["--json", "--daily-check"], ok_groups, {"CLOUDFLARE_OBSERVE_API_TOKEN": "tok"})
        self.assertEqual(code, 0)
        parsed = json.loads(out)
        self.assertEqual(parsed["daily_check"]["anomalies"], [])
        self.assertEqual(parsed["daily_check"]["classes"][0]["class"], "TrustRoom")

        # Spike fails even when billing cycle projection is well below --fail-at 80.
        code, out, _ = run_main(["--daily-check", "--fail-at", "80"], spike_groups, {"CLOUDFLARE_OBSERVE_API_TOKEN": "tok"})
        self.assertEqual(code, 1)
        self.assertIn("TrustRoom", out)
        self.assertIn("SPIKE", out)

        # Failed daily query -> exit 2.
        code, _, err = run_main(["--daily-check"], None, {"CLOUDFLARE_API_TOKEN": "tok"})
        self.assertEqual(code, 2)
        self.assertIn("Daily DO analytics query failed", err)


if __name__ == "__main__":
    unittest.main()
