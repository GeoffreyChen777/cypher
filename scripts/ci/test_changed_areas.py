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
ALL = {"rust": True, "ios": True}
NONE = {"rust": False, "ios": False}


class Areas(unittest.TestCase):
    def test_unknown_changes_run_everything(self):
        self.assertEqual(changed_areas.areas(None), ALL)

    def test_changes_to_ci_itself_run_everything(self):
        for path in (".github/workflows/ci.yml", ".github/actions/setup-rust/action.yml",
                     "scripts/ci/changed_areas.py"):
            self.assertEqual(changed_areas.areas(["docs/README.md", path]), ALL, path)

    def test_documentation_and_web_changes_skip_both(self):
        for path in ("docs/operations/ci-cd.md", "README.md", "AGENTS.md", "LICENSE",
                     ".editorconfig", ".agents/skills/cypher-dev-app/SKILL.md",
                     ".github/workflows/deploy.yml", ".github/workflows/release-macos.yml",
                     ".github/workflows/cf-usage-guard.yml", ".github/actionlint.yaml",
                     "apps/landing/public/index.html", "apps/www-redirect/wrangler.jsonc",
                     "apps/edge/src/index.ts", "apps/edge/package-lock.json",
                     "prototypes/example.html", "scripts/ops/cf-usage.py"):
            self.assertEqual(changed_areas.areas([path]), NONE, path)

    def test_pure_pi_runtime_changes_skip_rust_and_ios(self):
        for path in ("pi-runtime/agy-driver/driver.ts", "pi-runtime/claude-driver/driver.ts",
                     "pi-runtime/extensions/cypher-permissions.ts", "pi-runtime/release.json"):
            self.assertEqual(changed_areas.areas([path]), NONE, path)

    def test_rust_read_pi_runtime_files_run_rust_alone(self):
        for path in ("pi-runtime/provider-service.mjs", "pi-runtime/policy/config.ts",
                     "pi-runtime/model-service.mjs", "pi-runtime/agents/planner.md",
                     "pi-runtime/claude-driver/models.json"):
            self.assertEqual(changed_areas.areas([path]), {"rust": True, "ios": False}, path)

    def test_standalone_swift_vector_runners_skip_rust_and_run_swift_vectors(self):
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
            self.assertEqual(changed_areas.areas([path]), {"rust": False, "ios": True}, path)

    def test_rust_changes_run_rust_alone(self):
        for path in ("crates/engine/src/lib.rs", "apps/cypher/src/main.rs", "Cargo.lock",
                     "rust-toolchain.toml", "pi-runtime/provider-service.mjs",
                     "packaging/cypher.png", "scripts/demo/tasks-app/README.md",
                     "scripts/tests/test-linux-cli.py", "apps/edge/src/install.sh",
                     "crates/ui/assets/sounds/README.md"):
            self.assertEqual(changed_areas.areas([path]), {"rust": True, "ios": False}, path)

    def test_shared_inputs_run_both(self):
        for path in ("protocol/vectors/chat-frames-v1.json", "scripts/check.sh"):
            self.assertEqual(changed_areas.areas([path]), ALL, path)

    def test_a_path_nobody_listed_runs_rust(self):
        self.assertEqual(changed_areas.areas(["a-new-directory/file"]),
                         {"rust": True, "ios": False})

    def test_one_relevant_file_among_many_is_enough(self):
        files = ["docs/README.md", "apps/landing/public/index.html", "crates/doc/src/lib.rs"]
        self.assertTrue(changed_areas.areas(files)["rust"])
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
                      ["protocol/vectors/device-trust-v1.json"],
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

    def test_files_rust_sources_include_from_outside_count_as_rust(self):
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

        def assert_counts_as_rust(source_rel, target):
            rel = os.path.relpath(target, ROOT).replace(os.sep, "/")
            if rel in ("crates", "apps/cypher") or rel.startswith(("crates/", "apps/cypher/")):
                return False
            if target.is_dir():
                files = [p for p in sorted(target.rglob("*")) if p.is_file()]
                self.assertTrue(files, f"{source_rel}: empty directory {rel}")
                for file in files:
                    file_rel = os.path.relpath(file, ROOT).replace(os.sep, "/")
                    with self.subTest(source=source_rel, path=file_rel):
                        self.assertTrue(changed_areas.areas([file_rel])["rust"])
            else:
                with self.subTest(source=source_rel, path=rel):
                    self.assertTrue(changed_areas.areas([rel])["rust"])
            return True

        manifest_checks = 0
        for source in list(ROOT.glob("crates/**/*.rs")) + list(ROOT.glob("apps/cypher/**/*.rs")):
            text = source.read_text()
            source_rel = str(source.relative_to(ROOT))
            for target in include.findall(text):
                path = os.path.relpath(os.path.normpath(source.parent / target), ROOT)
                with self.subTest(source=source_rel, path=path):
                    self.assertTrue(changed_areas.areas([path])["rust"])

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
                if assert_counts_as_rust(source_rel, Path(os.path.normpath(target))):
                    manifest_checks += 1
            for rel_target in manifest_concat.findall(text):
                target = Path(os.path.normpath(crate_root / rel_target))
                if assert_counts_as_rust(source_rel, target):
                    manifest_checks += 1
            for fmt_target in manifest_format.findall(text):
                if "{" in fmt_target:
                    prefix = fmt_target.split("{", 1)[0].rstrip("/")
                else:
                    prefix = fmt_target
                target = Path(os.path.normpath(crate_root / prefix))
                if assert_counts_as_rust(source_rel, target):
                    manifest_checks += 1

        self.assertGreater(manifest_checks, 0)

    def test_every_listed_file_exists(self):
        for path in changed_areas.RUST_READS:
            if "*" in path:
                self.assertTrue(any(p.is_file() for p in ROOT.glob(path)), path)
            else:
                self.assertTrue((ROOT / path).is_file(), path)
        for path in changed_areas.EVERYTHING + changed_areas.IOS:
            if "*" not in path:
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
