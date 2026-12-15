"""Tests for check-test-sleeps.py (run by `scripts/check.sh scripts`)."""
import importlib.util
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location(
    "check_test_sleeps", Path(__file__).with_name("check-test-sleeps.py")
)
sleeps = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(sleeps)


class RustTestLines(unittest.TestCase):
    def test_only_the_cfg_test_module_of_a_source_file_counts(self):
        text = "\n".join(
            [
                "fn product() { std::thread::sleep(d); }",
                "#[cfg(test)]",
                "mod tests {",
                "    fn helper() {",
                "        tokio::time::sleep(d).await;",
                "    }",
                "}",
                "fn after() { sleep(d); }",
            ]
        )
        lines = sleeps.rust_test_lines(Path("crates/x/src/lib.rs"), text)
        hits = [n for n, line in lines if sleeps.RUST_SLEEP.search(line)]
        self.assertEqual(hits, [5])

    def test_a_cfg_test_item_that_is_not_a_module_is_product_code(self):
        text = "#[cfg(test)]\nfn hook() { sleep(d); }\n"
        self.assertEqual(sleeps.rust_test_lines(Path("crates/x/src/lib.rs"), text), [])

    def test_files_under_tests_count_whole(self):
        text = "fn a() { sleep(d); }\n"
        self.assertEqual(len(sleeps.rust_test_lines(Path("crates/x/tests/it.rs"), text)), 1)
        self.assertEqual(len(sleeps.rust_test_lines(Path("crates/x/src/tests.rs"), text)), 1)


class Compare(unittest.TestCase):
    def test_a_new_sleep_fails_and_names_the_line(self):
        problems = sleeps.compare({"a.rs": [(3, "sleep(x)"), (9, "sleep(y)")]}, {"a.rs": 1})
        self.assertEqual(len(problems), 1)
        self.assertIn("a.rs:9: sleep(y)", problems[0])

    def test_an_unlisted_file_may_hold_none(self):
        self.assertTrue(sleeps.compare({"new.swift": [(1, "Task.sleep")]}, {}))

    def test_the_list_follows_a_removed_sleep_down(self):
        problems = sleeps.compare({}, {"a.rs": 2})
        self.assertEqual(len(problems), 1)
        self.assertIn("lower its entry", problems[0])

    def test_a_tree_that_matches_the_list_passes(self):
        self.assertEqual(sleeps.compare({"a.rs": [(1, "sleep(x)")]}, {"a.rs": 1}), [])


class Comments(unittest.TestCase):
    def test_comment_lines_do_not_count(self):
        self.assertTrue(sleeps.is_comment("    // no sleep(...) here"))
        self.assertTrue(sleeps.is_comment("   * setTimeout(...) in a doc comment"))
        self.assertFalse(sleeps.is_comment("    tokio::time::sleep(d).await; // why"))


if __name__ == "__main__":
    unittest.main()
