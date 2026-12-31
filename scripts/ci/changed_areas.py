#!/usr/bin/env python3
"""Decide which of ci.yml's domain-scoped jobs and steps a change needs.

    python3 scripts/ci/changed_areas.py                 # in ci.yml
    python3 scripts/ci/changed_areas.py --base origin/main
    python3 scripts/ci/changed_areas.py --files docs/README.md apps/ios/Cypher/App.swift

Six areas are optional; Repo checks always runs the fast workflow, script
and source-policy checks:

  rust       Lint and test (Linux): fmt, headless clippy, headless tests and
             the headless build/development-profile suites. Skipped only when
             every changed file is one of NOT_RUST below (including macOS-only
             paths) and not in RUST_READS. An unknown path runs both rust and
             macos.
  macos      Lint and test (macOS): fmt, workspace clippy and desktop UI tests.
             Runs whenever rust is true or any changed file matches MACOS_ONLY
             (cypher-ui, packaging and macOS icon/packaging scripts); pure
             MACOS_ONLY changes skip Lint and test (Linux) completely and still
             enforce cargo fmt inside Lint and test (macOS).
  ios        Lint and test (iOS): swift-format lint, simulator unit tests and
             offline launch. Runs when a changed file is one of IOS below, what
             the app and its tests are built from.
  edge       The Edge steps in Repo checks. Runs when a changed file touches
             apps/edge, shared protocol vectors, .node-version or
             scripts/check.sh.
  runtime    The Pi runtime step in Repo checks and Runtime sandbox (Linux
             x64/arm64). Runs when a changed file touches pi-runtime,
             crates/harness/src/pi, shared protocol vectors,
             scripts/package-pi-runtime.sh, .node-version or scripts/check.sh.
  installer  The Python 3.8 Ubuntu 20.04 installer regression step in Repo
             checks. Runs when a changed file touches the installer, Linux
             packaging script, CLI test suite or Ubuntu 20.04 harness.
The two vector stages fill in the other language when only one suite runs.

In ci.yml the changed files are a pull request's whole diff against its base,
or what a push to main added. When they cannot be determined, and on manual
runs, every area runs. Prints the verdict and writes it to $GITHUB_OUTPUT.
"""
import argparse
import fnmatch
import os
import subprocess
import sys

# Changing how CI decides or runs is a reason to run all of it.
EVERYTHING = (
    ".github/actions/*",
    ".github/workflows/ci.yml",
    "scripts/ci/changed_areas.py",
)

# What a Rust build or test reads from a directory NOT_RUST otherwise skips;
# test_changed_areas.py checks these against their users.
RUST_READS = (
    "apps/edge/src/install.sh",
    "pi-runtime/agents/*",
    "pi-runtime/claude-driver/models.json",
    "pi-runtime/model-service.mjs",
    "pi-runtime/policy/config.ts",
    "pi-runtime/provider-service.mjs",
)

# Paths compiled or exercised only on macOS (gpui desktop app, app bundle
# assets and macOS icon/packaging scripts). Headless `--no-default-features`
# Linux builds never compile or read them, while macOS lint/test and rustfmt do.
MACOS_ONLY = (
    "crates/ui/*",
    "packaging/*",
    "scripts/macos-icon.swift",
    "scripts/package-macos.sh",
    "scripts/tests/test-macos-icon.sh",
)

NOT_RUST = (
    ".agents/*",
    ".editorconfig",
    ".github/*",
    "AGENTS.md",
    "LICENSE",
    "README.md",
    "THIRD_PARTY_NOTICES.md",
    "apps/edge/*",
    "apps/ios/*",
    "apps/landing/*",
    "apps/www-redirect/*",
    "docs/*",
    "pi-runtime/*",
    "prototypes/*",
    "scripts/ops/*",
    "scripts/tests/*-vectors.swift",
) + MACOS_ONLY

IOS = (
    ".xcode-version",
    "apps/ios/*",
    "protocol/*",
    "scripts/check.sh",
    "scripts/ci/ios-unit-tests.sh",
    "scripts/ci/select-xcode.sh",
)

EDGE = (
    ".node-version",
    "apps/edge/*",
    "protocol/*",
    "scripts/check.sh",
)

RUNTIME = (
    ".node-version",
    "crates/harness/src/pi/*",
    "pi-runtime/*",
    "protocol/*",
    "scripts/check.sh",
    "scripts/package-pi-runtime.sh",
)

INSTALLER = (
    "apps/edge/src/install.sh",
    "scripts/check.sh",
    "scripts/ci/apt-install.sh",
    "scripts/ci/installer-py38.sh",
    "scripts/package-linux.sh",
    "scripts/tests/test-linux-cli.py",
)


# The two normal test suites each validate the committed wire fixtures.
# Avoid a second Swift build when XCTest already checks them, except when
# changing the standalone runners themselves (or explicitly running all CI).
SWIFT_MIRRORS = (
    "apps/ios/Cypher/Sync/*", "apps/ios/Cypher/Bots/*",
    "apps/ios/Cypher/Vendor/Argon2/*", "apps/ios/CypherTests/Sync/*",
    "apps/ios/CypherTests/Bots/WorkV2Tests.swift",
)
RUST_MIRRORS = tuple(f"crates/{name}/*" for name in ("sync", "doc", "trust", "e2e", "proto"))


def matches(path, patterns):
    # fnmatch's `*` crosses `/`, so `docs/*` is everything under docs/.
    return any(fnmatch.fnmatchcase(path, pattern) for pattern in patterns)


def areas(files):
    """Which optional areas a list of changed paths needs; None means unknown."""
    if files is None or any(matches(path, EVERYTHING) for path in files):
        return {
            "rust": True,
            "macos": True,
            "ios": True,
            "edge": True,
            "runtime": True,
            "installer": True,
        }
    rust = any(matches(path, RUST_READS) or not matches(path, NOT_RUST) for path in files)
    return {
        "rust": rust,
        "macos": rust or any(matches(path, MACOS_ONLY) for path in files),
        "ios": any(matches(path, IOS) for path in files),
        "edge": any(matches(path, EDGE) for path in files),
        "runtime": any(matches(path, RUNTIME) for path in files),
        "installer": any(matches(path, INSTALLER) for path in files),
    }


def vector_stages(files):
    full = areas(files)
    standalone = files is None or any(matches(path, EVERYTHING + (
        "scripts/tests/*-vectors.swift", "scripts/check.sh",
    )) for path in files)
    return {
        "rust_vectors": not full["rust"] and any(matches(path, SWIFT_MIRRORS) for path in files),
        "swift_vectors": standalone or (
            not full["ios"] and any(matches(path, RUST_MIRRORS) for path in files)
        ),
    }


def git(*arguments):
    return subprocess.run(("git",) + arguments, check=True, capture_output=True, text=True).stdout


def diff(old, new):
    # Without rename detection a moved file counts at both of its paths.
    return [path for path in git("diff", "--name-only", "--no-renames", "-z", old, new).split("\0")
            if path]


def changed_in_ci(event, before):
    """The files a workflow run is about, or None when that cannot be told."""
    try:
        if event == "pull_request":
            # The checkout is the merge of the pull request into its base;
            # against the base (its first parent) it is the whole pull request.
            if len(git("rev-list", "--parents", "-n", "1", "HEAD").split()) != 3:
                return None
            return diff("HEAD^1", "HEAD")
        if event == "push" and before.strip("0"):
            if subprocess.run(("git", "cat-file", "-e", before + "^{commit}"),
                              capture_output=True).returncode != 0:
                git("fetch", "--quiet", "--no-tags", "--depth=1", "origin", before)
            return diff(before, "HEAD")
    except subprocess.CalledProcessError as error:
        print("could not list the changed files: " + (error.stderr or str(error)).strip(),
              file=sys.stderr)
    return None


def main():
    parser = argparse.ArgumentParser(description="Which optional CI jobs a change needs.")
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--base", help="compare HEAD with its merge base with this ref")
    source.add_argument("--files", nargs="*", help="the changed paths themselves")
    options = parser.parse_args()
    if options.files is not None:
        files = options.files
    elif options.base:
        files = diff(git("merge-base", options.base, "HEAD").strip(), "HEAD")
    else:
        files = changed_in_ci(os.environ.get("GITHUB_EVENT_NAME", ""), os.environ.get("BEFORE", ""))
    needed = {**areas(files), **vector_stages(files)}
    if files is None:
        print("changed files unknown: every job runs")
    else:
        print("{} changed files".format(len(files)))
    lines = ["{}={}".format(area, "true" if run else "false") for area, run in sorted(needed.items())]
    print("\n".join(lines))
    output = os.environ.get("GITHUB_OUTPUT")
    if output:
        with open(output, "a") as handle:
            handle.write("\n".join(lines) + "\n")


if __name__ == "__main__":
    main()
