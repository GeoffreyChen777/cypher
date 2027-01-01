import contextlib
import io
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

import changed_areas

ROOT = Path(__file__).resolve().parents[2]
ALL_AREAS = ("rust", "macos", "ios", "edge", "runtime", "installer")
ALL = {area: True for area in ALL_AREAS}
NONE = {area: False for area in ALL_AREAS}


def expect(*enabled):
    return {area: area in enabled for area in ALL_AREAS}


class Areas(unittest.TestCase):
    def test_unknown_changes_run_everything(self):
        self.assertEqual(changed_areas.areas(None), ALL)

    def test_changes_to_ci_itself_run_everything(self):
        for path in (".github/workflows/ci.yml", ".github/actions/setup-rust/action.yml",
                     "scripts/ci/changed_areas.py"):
            self.assertEqual(changed_areas.areas(["docs/README.md", path]), ALL, path)

    def test_documentation_and_non_ci_files_skip_all_optional_areas(self):
        for path in ("docs/operations/ci-cd.md", "README.md", "AGENTS.md", "LICENSE",
                     "THIRD_PARTY_NOTICES.md", ".editorconfig",
                     ".agents/skills/cypher-dev-app/SKILL.md",
                     ".github/workflows/deploy.yml", ".github/workflows/release-macos.yml",
                     ".github/workflows/release-linux.yml", ".github/workflows/release-ios.yml",
                     ".github/workflows/cf-usage-guard.yml", ".github/actionlint.yaml",
                     "apps/landing/public/index.html", "apps/www-redirect/wrangler.jsonc",
                     "prototypes/example.html", "scripts/ops/cf-usage.py"):
            self.assertEqual(changed_areas.areas([path]), NONE, path)

    def test_macos_only_changes_skip_headless_rust_and_run_macos_alone(self):
        for path in ("crates/ui/src/lib.rs", "crates/ui/assets/sounds/README.md",
                     "packaging/cypher.png", "packaging/AppIcon.icon/icon.json",
                     "packaging/macos/Info.plist", "scripts/package-macos.sh",
                     "scripts/tests/test-macos-icon.sh"):
            self.assertEqual(changed_areas.areas([path]), expect("macos"), path)

    def test_pure_edge_changes_run_edge_alone(self):
        for path in ("apps/edge/src/index.ts", "apps/edge/package-lock.json",
                     "apps/edge/test/workerd/chat-log.workerd.test.ts"):
            self.assertEqual(changed_areas.areas([path]), expect("edge"), path)

    def test_install_sh_runs_rust_macos_edge_and_installer(self):
        self.assertEqual(
            changed_areas.areas(["apps/edge/src/install.sh"]),
            expect("rust", "macos", "edge", "installer"),
        )

    def test_pure_pi_runtime_changes_run_runtime_alone(self):
        for path in ("pi-runtime/agy-driver/driver.ts", "pi-runtime/claude-driver/driver.ts",
                     "pi-runtime/extensions/cypher-permissions.ts", "pi-runtime/release.json"):
            self.assertEqual(changed_areas.areas([path]), expect("runtime"), path)

    def test_rust_read_pi_runtime_files_run_rust_macos_and_runtime(self):
        for path in ("pi-runtime/provider-service.mjs", "pi-runtime/policy/config.ts",
                     "pi-runtime/model-service.mjs", "pi-runtime/agents/planner.md",
                     "pi-runtime/claude-driver/models.json"):
            self.assertEqual(
                changed_areas.areas([path]),
                expect("rust", "macos", "runtime"),
                path,
            )

    def test_harness_pi_tools_run_rust_macos_and_runtime(self):
        for path in ("crates/harness/src/pi/desktop-tools.ts",
                     "crates/harness/src/pi/bot-tools.test.mjs",
                     "crates/harness/src/pi/memory.ts"):
            self.assertEqual(
                changed_areas.areas([path]),
                expect("rust", "macos", "runtime"),
                path,
            )

    def test_installer_harness_files_run_installer(self):
        for path in ("scripts/ci/installer-py38.sh", "scripts/ci/apt-install.sh",
                     "scripts/package-linux.sh", "scripts/tests/test-linux-cli.py"):
            self.assertEqual(
                changed_areas.areas([path]),
                expect("rust", "macos", "installer"),
                path,
            )

    def test_package_pi_runtime_script_runs_runtime(self):
        self.assertEqual(
            changed_areas.areas(["scripts/package-pi-runtime.sh"]),
            expect("rust", "macos", "runtime"),
        )

    def test_standalone_swift_vector_runners_skip_all_areas_and_run_swift_vectors(self):
        path = "scripts/tests/e2e-vectors.swift"
        self.assertEqual(changed_areas.areas([path]), NONE)
        self.assertEqual(changed_areas.vector_stages([path]),
                         {"rust_vectors": False, "swift_vectors": True})

    def test_ios_changes_run_ios_alone(self):
        for path in ("apps/ios/Cypher/Home/HomeView.swift", "apps/ios/CypherTests/TestSupport.swift",
                     "apps/ios/Cypher.xcodeproj/project.pbxproj", "apps/ios/README.md",
                     "apps/ios/Cypher/Sync/RegistryClient.swift",
                     "apps/ios/Cypher/Sync/StreamPreview.swift",
                     "apps/ios/Cypher/Vendor/Argon2/core.c"):
            self.assertEqual(changed_areas.areas([path]), expect("ios"), path)

    def test_headless_rust_changes_run_rust_and_macos(self):
        for path in ("crates/engine/src/lib.rs", "apps/cypher/src/main.rs", "Cargo.lock",
                     "rust-toolchain.toml", "scripts/demo/tasks-app/README.md"):
            self.assertEqual(changed_areas.areas([path]), expect("rust", "macos"), path)

    def test_shared_inputs_run_their_dependent_areas(self):
        self.assertEqual(
            changed_areas.areas(["protocol/vectors/chat-frames-v1.json"]),
            expect("rust", "macos", "ios", "edge", "runtime"),
        )
        self.assertEqual(changed_areas.areas(["scripts/check.sh"]), ALL)
        self.assertEqual(
            changed_areas.areas([".node-version"]),
            expect("rust", "macos", "edge", "runtime"),
        )

    def test_a_path_nobody_listed_runs_rust_and_macos(self):
        self.assertEqual(
            changed_areas.areas(["a-new-directory/file"]),
            expect("rust", "macos"),
        )

    def test_one_relevant_file_among_many_is_enough(self):
        files = ["docs/README.md", "apps/landing/public/index.html", "crates/doc/src/lib.rs"]
        self.assertEqual(changed_areas.areas(files), expect("rust", "macos"))
        self.assertEqual(changed_areas.areas([]), NONE)


class Inputs(unittest.TestCase):
    def test_wire_changes_always_check_both_languages_without_rebuilding_both(self):
        for path in ("crates/e2e/src/envelope.rs", "crates/sync/src/stream_preview.rs",
                     "crates/doc/src/command_auth.rs", "crates/trust/src/lib.rs",
                     "crates/proto/src/bot_records.rs", "scripts/tests/e2e-vectors.swift"):
            self.assertEqual(changed_areas.vector_stages([path]),
                             {"rust_vectors": False, "swift_vectors": True}, path)
        for path in ("apps/ios/Cypher/Sync/DeviceTrust.swift", "apps/ios/Cypher/Bots/BotRecords.swift"):
            self.assertEqual(changed_areas.vector_stages([path]),
                             {"rust_vectors": True, "swift_vectors": False}, path)
        for files in ([], ["apps/ios/Cypher/Home/HomeView.swift"], ["crates/engine/src/lib.rs"],
                      ["crates/ui/src/lib.rs"], ["protocol/vectors/device-trust-v1.json"],
                      ["crates/e2e/src/lib.rs", "apps/ios/Cypher/Sync/E2EKeys.swift"]):
            self.assertFalse(any(changed_areas.vector_stages(files).values()), files)
        self.assertTrue(changed_areas.vector_stages(None)["swift_vectors"])
        self.assertTrue(changed_areas.vector_stages(
            ["apps/ios/App.swift", "scripts/tests/command-signing-vectors.swift"])["swift_vectors"])

    def test_all_standalone_swift_inputs_have_a_rust_counterpart(self):
        check = (ROOT / "scripts/check.sh").read_text()
        stage = check[check.index("stage_macos_vectors()"):check.index("stage_macos()")]
        compiled = set(re.findall(r"apps/\S+\.swift", stage))
        self.assertTrue(compiled)
        for path in compiled:
            self.assertTrue(changed_areas.vector_stages([path])["rust_vectors"], path)

    def test_files_rust_sources_include_from_outside_count_as_rust_or_macos(self):
        # include_str!/include_bytes! of a path that leaves crates/ or apps/cypher/.
        include = re.compile(r'include_(?:str|bytes)!\(\s*"((?:\.\./)+[^"]+)"')
        # env!("CARGO_MANIFEST_DIR") relative joins/concats/formats leaving the crate.
        manifest_join = re.compile(
            r'env!\(\s*"CARGO_MANIFEST_DIR"\s*\)\s*\)\s*'
            r'\.join\(\s*"((?:\.\./)+(?:[^"]+|\.\.)|\.\.)"\s*\)'
            r'((?:\s*\.join\(\s*(?:"[^"]+"|[A-Z][A-Z0-9_]*)\s*\))*)',
        )
        manifest_concat = re.compile(
            r'concat!\(\s*env!\(\s*"CARGO_MANIFEST_DIR"\s*\)\s*,\s*"/?((?:\.\./)+[^"]+)"\s*\)',
        )
        manifest_format = re.compile(
            r'format!\(\s*"\{\}/((?:\.\./)+[^"]+)"\s*,\s*env!\(\s*"CARGO_MANIFEST_DIR"\s*\)\s*\)',
        )
        const_str = re.compile(r'\bconst\s+([A-Z][A-Z0-9_]*)\s*:\s*&str\s*=\s*"([^"]+)"')
        chained_join = re.compile(r'\.join\(\s*(?:"([^"]+)"|([A-Z][A-Z0-9_]*))\s*\)')

        def crate_dir(source):
            for parent in source.parents:
                if (parent / "Cargo.toml").is_file():
                    return parent
            raise AssertionError(f"no Cargo.toml above {source}")

        packaging_reads = 0

        def assert_covered(source_rel, target):
            nonlocal packaging_reads
            rel = os.path.relpath(target, ROOT).replace(os.sep, "/")
            is_ui = source_rel.startswith("crates/ui/")
            if not is_ui:
                # Headless crates and apps/cypher must never read macOS-only UI or packaging files.
                self.assertFalse(
                    rel in ("crates/ui", "packaging") or rel.startswith(("crates/ui/", "packaging/")),
                    f"headless source {source_rel} reads macOS-only path {rel}",
                )
            if rel in ("crates", "apps/cypher") or rel.startswith(("crates/", "apps/cypher/")):
                return False
            if is_ui and (rel == "packaging" or rel.startswith("packaging/")):
                packaging_reads += 1
            area = "macos" if is_ui else "rust"
            if target.is_dir():
                files = [p for p in sorted(target.rglob("*")) if p.is_file()]
                self.assertTrue(files, f"{source_rel}: empty directory {rel}")
                for file in files:
                    file_rel = os.path.relpath(file, ROOT).replace(os.sep, "/")
                    with self.subTest(source=source_rel, path=file_rel, area=area):
                        self.assertTrue(changed_areas.areas([file_rel])[area])
            else:
                with self.subTest(source=source_rel, path=rel, area=area):
                    self.assertTrue(changed_areas.areas([rel])[area])
            return True

        manifest_checks = 0
        for source in list(ROOT.glob("crates/**/*.rs")) + list(ROOT.glob("apps/cypher/**/*.rs")):
            text = source.read_text()
            source_rel = str(source.relative_to(ROOT))
            for target in include.findall(text):
                path = Path(os.path.normpath(source.parent / target))
                assert_covered(source_rel, path)

            if "CARGO_MANIFEST_DIR" not in text:
                continue
            crate_root = crate_dir(source)
            consts = dict(const_str.findall(text))
            for first, rest in manifest_join.findall(text):
                target = crate_root / first
                for literal, ident in chained_join.findall(rest):
                    if literal:
                        target = target / literal
                    elif ident in consts:
                        target = target / consts[ident]
                if assert_covered(source_rel, Path(os.path.normpath(target))):
                    manifest_checks += 1
            for rel_target in manifest_concat.findall(text):
                target = Path(os.path.normpath(crate_root / rel_target))
                if assert_covered(source_rel, target):
                    manifest_checks += 1
            for fmt_target in manifest_format.findall(text):
                if "{" in fmt_target:
                    prefix = fmt_target.split("{", 1)[0].rstrip("/")
                else:
                    prefix = fmt_target
                target = Path(os.path.normpath(crate_root / prefix))
                if assert_covered(source_rel, target):
                    manifest_checks += 1

        self.assertGreater(manifest_checks, 0)
        self.assertGreater(packaging_reads, 0)

    def _scan_js_external_reads(self, base_dir):
        rel_lit = re.compile(r'["\'`]((?:\.\./)+[^"\'`\s]+)["\'`]')
        join_call = re.compile(r'\b(?:join|resolve)\s*\(([^)]+)\)')
        str_lit = re.compile(r'["\']([^"\']+)["\']')
        hits = []
        for pattern in ("**/*.ts", "**/*.mjs", "**/*.js"):
            for src in sorted((ROOT / base_dir).glob(pattern)):
                if "node_modules" in src.parts:
                    continue
                text = src.read_text(errors="ignore")
                src_rel = src.relative_to(ROOT).as_posix()
                candidates = []
                for literal in rel_lit.findall(text):
                    if "${" not in literal and "*" not in literal:
                        candidates.append(Path(os.path.normpath(src.parent / literal)))
                for args_str in join_call.findall(text):
                    parts = str_lit.findall(args_str)
                    if ".." in parts:
                        sub = parts[parts.index(".."):]
                        candidates.append(Path(os.path.normpath(src.parent.joinpath(*sub))))
                for target in candidates:
                    try:
                        rel = target.relative_to(ROOT).as_posix()
                    except ValueError:
                        continue
                    if rel != "." and rel != base_dir and not rel.startswith(base_dir + "/") and target.exists():
                        hits.append((src_rel, target, rel))
        return hits

    def test_edge_external_reads_stay_under_protocol_and_trigger_edge(self):
        hits = self._scan_js_external_reads("apps/edge")
        self.assertTrue(hits)
        for src_rel, target, rel in hits:
            with self.subTest(source=src_rel, path=rel):
                self.assertTrue(rel == "protocol" or rel.startswith("protocol/"),
                                f"apps/edge source {src_rel} reads outside protocol/: {rel}")
                sample = next(p for p in sorted(target.rglob("*")) if p.is_file()) if target.is_dir() else target
                sample_rel = sample.relative_to(ROOT).as_posix()
                self.assertTrue(changed_areas.areas([sample_rel])["edge"])

    def test_pi_runtime_external_reads_trigger_runtime(self):
        hits = self._scan_js_external_reads("pi-runtime") + self._scan_js_external_reads("crates/harness/src/pi")
        self.assertTrue(hits)
        for src_rel, target, rel in hits:
            if target.is_dir():
                files = [p for p in sorted(target.rglob("*")) if p.is_file()]
                self.assertTrue(files, f"{src_rel}: empty directory {rel}")
                for file in files:
                    file_rel = file.relative_to(ROOT).as_posix()
                    with self.subTest(source=src_rel, path=file_rel):
                        self.assertTrue(changed_areas.areas([file_rel])["runtime"])
            else:
                with self.subTest(source=src_rel, path=rel):
                    self.assertTrue(changed_areas.areas([rel])["runtime"])

    def test_every_listed_file_exists(self):
        for path in (changed_areas.EVERYTHING + changed_areas.RUST_READS + changed_areas.MACOS_ONLY
                     + changed_areas.IOS + changed_areas.EDGE + changed_areas.RUNTIME
                     + changed_areas.INSTALLER):
            if path.endswith("/*"):
                directory = ROOT / path[:-2]
                self.assertTrue(directory.is_dir(), path)
                self.assertTrue(any(p.is_file() for p in directory.rglob("*")), path)
            elif "*" in path:
                self.assertTrue(any(p.is_file() for p in ROOT.glob(path)), path)
            else:
                self.assertTrue((ROOT / path).is_file(), path)


class ChangedInCi(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.addCleanup(os.chdir, os.getcwd())
        os.chdir(directory.name)
        self.git("init", "--quiet")
        self.git("symbolic-ref", "HEAD", "refs/heads/main")
        self.commit("base", {"docs/a.txt": "a", "crates/x/src/lib.rs": "x"})

    def git(self, *arguments):
        environment = dict(os.environ, GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@example.invalid",
                           GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@example.invalid",
                           GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_SYSTEM=os.devnull)
        return subprocess.run(("git",) + arguments, check=True, capture_output=True, text=True,
                              env=environment).stdout.strip()

    def commit(self, message, files):
        for path, text in files.items():
            Path(path).parent.mkdir(parents=True, exist_ok=True)
            Path(path).write_text(text)
        self.git("add", "--all")
        self.git("commit", "--quiet", "--message", message)
        return self.git("rev-parse", "HEAD")

    def test_a_pull_request_is_its_merge_commit_against_the_base(self):
        self.git("checkout", "--quiet", "-b", "feature")
        self.commit("one", {"docs/b.txt": "b"})
        self.commit("two", {"apps/ios/App.swift": "s"})
        self.git("checkout", "--quiet", "main")
        self.commit("main moved", {"crates/x/src/lib.rs": "changed on main"})
        self.git("merge", "--quiet", "--no-ff", "--message", "merge", "feature")
        self.assertEqual(changed_areas.changed_in_ci("pull_request", ""),
                         ["apps/ios/App.swift", "docs/b.txt"])

    def test_a_pull_request_checkout_that_is_no_merge_is_unknown(self):
        self.assertIsNone(changed_areas.changed_in_ci("pull_request", ""))

    def test_a_push_is_everything_since_before(self):
        before = self.git("rev-parse", "HEAD")
        self.commit("one", {"docs/b.txt": "b"})
        self.commit("two", {"crates/x/src/lib.rs": "changed"})
        self.assertEqual(changed_areas.changed_in_ci("push", before),
                         ["crates/x/src/lib.rs", "docs/b.txt"])

    def test_a_moved_file_counts_at_both_paths(self):
        before = self.git("rev-parse", "HEAD")
        self.git("mv", "crates/x/src/lib.rs", "docs/lib.rs")
        self.git("commit", "--quiet", "--message", "move")
        self.assertEqual(changed_areas.changed_in_ci("push", before),
                         ["crates/x/src/lib.rs", "docs/lib.rs"])

    def test_a_push_without_a_usable_before_and_a_manual_run_are_unknown(self):
        self.assertIsNone(changed_areas.changed_in_ci("push", "0" * 40))
        self.assertIsNone(changed_areas.changed_in_ci("push", ""))
        with contextlib.redirect_stderr(io.StringIO()) as stderr:
            self.assertIsNone(changed_areas.changed_in_ci("push", "1" * 40))
        self.assertIn("could not list the changed files", stderr.getvalue())
        self.assertIsNone(changed_areas.changed_in_ci("workflow_dispatch", ""))


if __name__ == "__main__":
    unittest.main()
