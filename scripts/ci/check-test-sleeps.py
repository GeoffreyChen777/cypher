#!/usr/bin/env python3
"""Reject new sleeps in test code.

    python3 scripts/ci/check-test-sleeps.py            # check
    python3 scripts/ci/check-test-sleeps.py --list     # print every sleep found

A test that sleeps and then asserts passes on a fast machine and fails on a
slow one, or passes falsely when the thing it waits for comes late
(docs/development/flaky-tests.md). Tests wait on the condition they assert:
`support::wait_until`/`wait_for` (Rust), `waitUntil` (Swift), `until`
(pi-runtime, Edge), or a paused clock. The sleeps that remain are counted per
file in scripts/ci/test-sleeps.txt. A file may hold at most its count; a file
not listed may hold none. The counts only go down: a file with fewer sleeps
than listed fails too, so the list is lowered in the same change and never
leaves room for a new sleep.

What counts as a sleep, by language:
  Rust   sleep( / sleep_until( in files under a tests/ directory, files named
         tests.rs, and every #[cfg(test)] module of other files;
  Swift  Task.sleep, Thread.sleep, usleep(, asyncAfter( in apps/ios test targets;
  JS/TS  setTimeout(, setInterval(, sleep( in pi-runtime and Edge test files
         and their test support.
Comment lines are not counted.
"""
import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
ALLOWLIST = ROOT / "scripts/ci/test-sleeps.txt"

RUST_SLEEP = re.compile(r"\bsleep(?:_until)?\s*\(")
SWIFT_SLEEP = re.compile(r"\b(?:Task\.sleep|Thread\.sleep|usleep\s*\(|asyncAfter\s*\()")
JS_SLEEP = re.compile(r"\b(?:setTimeout|setInterval|sleep)\s*\(")
CFG_TEST = re.compile(r"^\s*#\[cfg\(test\)\]")
MOD_DECL = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*\{")


def is_comment(line: str) -> bool:
    stripped = line.lstrip()
    return stripped.startswith(("//", "///", "*", "/*", "#"))


def rust_test_lines(path: Path, text: str) -> list[tuple[int, str]]:
    """The lines of `text` that are test code."""
    lines = text.splitlines()
    parts = path.parts
    if "tests" in parts or path.name == "tests.rs" or path.name.endswith("_tests.rs"):
        return list(enumerate(lines, 1))
    out: list[tuple[int, str]] = []
    depth = None  # brace depth inside a #[cfg(test)] module, when in one
    armed = False
    for number, line in enumerate(lines, 1):
        if depth is None:
            if CFG_TEST.match(line):
                armed = True
                continue
            if armed and MOD_DECL.match(line):
                depth = line.count("{") - line.count("}")
                armed = False
                if depth <= 0:
                    depth = None
                continue
            if armed and line.strip() and not line.lstrip().startswith("#["):
                armed = False
            continue
        out.append((number, line))
        depth += line.count("{") - line.count("}")
        if depth <= 0:
            depth = None
    return out


def rust_files():
    for base in ("crates", "apps/cypher"):
        yield from (ROOT / base).rglob("*.rs")


def swift_files():
    for base in ("apps/ios/CypherTests", "apps/ios/CypherUITests"):
        yield from (ROOT / base).rglob("*.swift")


def js_files():
    for path in (ROOT / "pi-runtime").rglob("*"):
        if "node_modules" in path.parts or not path.is_file():
            continue
        if path.name.endswith((".test.mjs", ".test.js", ".test.ts")) or "test-support" in path.parts:
            yield path
    for base in ("apps/edge/test", "apps/ios/DiffRenderer/test"):
        for path in (ROOT / base).rglob("*"):
            if "node_modules" not in path.parts and path.suffix in (".ts", ".mjs", ".js"):
                yield path


def scan() -> dict[str, list[tuple[int, str]]]:
    """Every sleep in test code: {relative path: [(line, text)]}."""
    found: dict[str, list[tuple[int, str]]] = {}

    def add(path: Path, hits):
        hits = [(n, line.strip()) for n, line in hits]
        if hits:
            found[path.relative_to(ROOT).as_posix()] = hits

    for path in rust_files():
        if "target" in path.relative_to(ROOT).parts:
            continue
        text = path.read_text(encoding="utf-8", errors="replace")
        add(path, [(n, l) for n, l in rust_test_lines(path, text) if RUST_SLEEP.search(l) and not is_comment(l)])
    for path in swift_files():
        text = path.read_text(encoding="utf-8", errors="replace")
        add(path, [(n, l) for n, l in enumerate(text.splitlines(), 1) if SWIFT_SLEEP.search(l) and not is_comment(l)])
    for path in js_files():
        text = path.read_text(encoding="utf-8", errors="replace")
        add(path, [(n, l) for n, l in enumerate(text.splitlines(), 1) if JS_SLEEP.search(l) and not is_comment(l)])
    return found


def read_allowlist(path: Path = ALLOWLIST) -> dict[str, int]:
    allowed: dict[str, int] = {}
    for number, raw in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        count, _, file = line.partition(" ")
        if not count.isdigit() or not file.strip():
            raise SystemExit(f"{path.name}:{number}: expected '<count> <path>', got {raw!r}")
        allowed[file.strip()] = int(count)
    return allowed


def compare(found: dict[str, list[tuple[int, str]]], allowed: dict[str, int]) -> list[str]:
    """Problems, one per line; empty when the tree matches the list."""
    problems = []
    for file in sorted(set(found) | set(allowed)):
        have = len(found.get(file, []))
        may = allowed.get(file, 0)
        if have > may:
            lines = "\n".join(f"    {file}:{n}: {text}" for n, text in found[file])
            problems.append(
                f"{file}: {have} sleep(s) in test code, {may} allowed. Wait on the condition the test "
                f"asserts instead (docs/development/flaky-tests.md):\n{lines}"
            )
        elif have < may:
            problems.append(
                f"{file}: {have} sleep(s), the list allows {may}: lower its entry in "
                f"{ALLOWLIST.relative_to(ROOT)} to {have}" + (" (or remove it)" if have == 0 else "")
            )
    return problems


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--list", action="store_true", help="print every sleep found and exit")
    args = parser.parse_args(argv)
    found = scan()
    if args.list:
        for file, hits in sorted(found.items()):
            for n, text in hits:
                print(f"{file}:{n}: {text}")
        print(f"{sum(len(h) for h in found.values())} sleeps in {len(found)} files")
        return 0
    problems = compare(found, read_allowlist())
    for problem in problems:
        print(problem, file=sys.stderr)
    if problems:
        return 1
    print(f"test sleeps: {sum(len(h) for h in found.values())} in {len(found)} files, all on the list")
    return 0


if __name__ == "__main__":
    sys.exit(main())
