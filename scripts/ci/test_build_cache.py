"""Exercise the local manager with disposable homes; never scan a real user cache."""

import contextlib
import io
import json
import os
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile
import unittest

from build_cache import Cache, GIB, lock, size
from cache_service import definition
from dev_snapshot import launcher, publish

ROOT = Path(__file__).resolve().parents[2]


class BuildCacheTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        self.cache = Cache(self.home)
        self.cache.prepare()
        self.cache.free = lambda: 60 * GIB
        self.outside = self.home / 'must-survive'
        self.outside.write_text('user data')

    def tearDown(self):
        self.assertEqual(self.outside.read_text(), 'user data')

    def fill(self, pool='dev', used=1):
        record = self.cache.registered(pool, create=True)
        for path in self.cache.paths(pool):
            (path / 'output').write_bytes(b'x' * 8192)
        self.cache.save(pool, dict(record, used=used))
        return self.cache.paths(pool)[0]

    def collect(self, **kw):
        out = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            self.cache.collect(**kw)
        return out.getvalue()

    def test_preview_does_not_create_cache_lock_or_state_directories(self):
        untouched = self.home / 'clean'
        untouched.mkdir()
        cache = Cache(untouched)
        with contextlib.redirect_stdout(io.StringIO()):
            cache.collect(dry=True)
            cache.collect(status=True)
        self.assertEqual(list(untouched.iterdir()), [])

    def test_idle_incremental_before_dependencies_and_no_double_count(self):
        root = self.fill()
        inc = root / 'debug/incremental'
        inc.mkdir(parents=True)
        (inc / 'old').write_bytes(b'x' * 65536)
        self.cache.cfg['dev'] = (size(root) - size(inc) + 1) / GIB
        result = self.collect(dry=True)
        self.assertIn('incremental', result)
        self.assertNotIn('evict rust/dev:', result)
        self.assertTrue(inc.is_dir())
        self.collect()
        self.assertFalse(inc.exists())
        self.assertTrue((root / 'output').is_file())

    def test_reclaims_oldest_pool_and_can_recreate(self):
        old = self.fill('verify', 1)
        warm = self.fill('dev', 2)
        self.cache.free = lambda: 60 * GIB if not old.exists() else 39 * GIB
        self.collect()
        self.assertFalse(old.exists())
        self.assertTrue(warm.exists())
        self.fill('verify')
        self.assertTrue(old.exists())

    def test_critical_disk_sweeps_only_idle_registered_paths(self):
        root = self.fill('verify')
        dev = self.fill('dev')
        self.fill('ios')
        extra = self.cache.root / 'not-a-pool'
        extra.mkdir()
        (root / 'link').symlink_to(self.outside)
        self.cache.free = lambda: 12 * GIB
        with self.cache.lease('dev'):
            self.assertIn('busy', self.collect(status=True))
            self.collect()
            self.assertTrue(dev.exists())
            self.assertFalse(root.exists())
            self.assertTrue(extra.exists())
            self.assertFalse(any(p.exists() for p in self.cache.paths('ios')))

    def test_paths_must_be_registered_and_unchanged(self):
        root = self.fill()
        root.rename(root.with_name('old'))
        root.mkdir()
        self.cache.free = lambda: GIB
        with self.assertRaisesRegex(ValueError, 'unregistered'):
            self.collect()
        self.assertTrue(root.exists())

    def test_refuses_symlinked_ancestor_and_incremental(self):
        root = self.fill()
        (root / 'debug').mkdir()
        link = root / 'debug/incremental'
        link.symlink_to(self.home)
        self.cache.free = lambda: GIB
        with self.assertRaises(ValueError):
            self.collect()
        link.unlink()
        root.parent.rename(self.home / 'real')
        root.parent.symlink_to(self.home / 'real')
        with self.assertRaises(ValueError):
            self.collect()

    def test_preflight_guards_before_spawning(self):
        for free, reason in ((8, 'emergency'), (19, 'low space')):
            self.cache.free = lambda: free * GIB
            with self.assertRaisesRegex(RuntimeError, reason), contextlib.redirect_stderr(io.StringIO()):
                self.cache.run('dev', ['no-such-command'])

    def test_isolated_profile_environment_and_exit_codes(self):
        for pool in ('dev', 'verify', 'ios'):
            paths = self.cache.paths(pool)
            result = self.home / 'env.json'
            keys = ('CARGO_TARGET_DIR', 'CARGO_INCREMENTAL', 'CARGO_PROFILE_DEV_DEBUG', 'CARGO_BUILD_JOBS',
                    'IOS_TEST_DERIVED_DATA', 'CYPHER_SPM_CACHE')
            command = [sys.executable, '-c',
                       'import os,json,sys; open(sys.argv[1],"w").write(json.dumps([os.getenv(k) for k in sys.argv[2:]])); sys.exit(7)',
                       str(result), *keys]
            self.assertEqual(self.cache.run(pool, command), 7)
            env = json.loads(result.read_text())
            if pool == 'ios':
                self.assertEqual(env[4:], list(map(str, paths)))
            else:
                self.assertEqual(env[:4], [str(paths[0]), '1' if pool == 'dev' else '0',
                                          'line-tables-only' if pool == 'dev' else '0', '2'])
            with lock(self.cache.locks / pool) as fd:
                self.assertIsNotNone(fd)

    def test_same_pool_is_exclusive_and_slots_bound_concurrency(self):
        with self.cache.lease('dev'), self.cache.lease('verify'):
            for name in ('dev', 'verify', 'slot-0', 'slot-1'):
                with lock(self.cache.locks / name) as fd:
                    self.assertIsNone(fd)
        with self.cache.lease('ios') as handles:
            self.assertEqual(len(handles), 2)

    def test_snapshot_is_independent_and_locked_until_published(self):
        dest = self.home / 'instance'
        dest.mkdir()
        source = dict(checkout=str(ROOT), commit='abc', branch='demo')

        def snapshot(binary):
            with lock(self.cache.locks / 'dev') as fd:
                self.assertIsNone(fd)
            publish(binary, dest, source, 'development')
        # Use a fixture rather than relocating a system-signed macOS executable.
        cmd = [sys.executable, '-c', """
from pathlib import Path
import os
binary = Path(os.environ['CARGO_TARGET_DIR']) / 'debug/cypher'
binary.parent.mkdir()
binary.write_text('#!/bin/sh\\necho "$1"\\n')
binary.chmod(0o700)
"""]
        self.assertEqual(self.cache.run('dev', cmd, snapshot), 0)
        self.cache.free = lambda: 8 * GIB
        self.collect()
        self.assertFalse(self.cache.paths('dev')[0].exists())
        self.assertEqual(subprocess.check_output([dest / 'bin/cypher', 'ok']).strip(), b'ok')
        self.assertEqual(json.loads((dest / 'bin/build.json').read_text())['commit'], 'abc')
        plist = launcher(dest)
        self.assertEqual(plist['ProcessType'], 'Interactive')
        self.assertEqual(plist['EnvironmentVariables']['CYPHER_ENGINE_DATA_DIR'], str(dest))
        self.assertNotIn('CYPHER_EDGE_TOKEN', plist['EnvironmentVariables'])

    def test_bad_config_fails_closed(self):
        for config in ({'dev': -1}, {'jobs': 40}, {'critical': 53}, {'root': '/'}):
            self.cache.config.write_text(json.dumps(config))
            with self.assertRaises(ValueError):
                Cache(self.home)

    def test_service_is_checkout_independent(self):
        info = plistlib.loads(plistlib.dumps(definition(self.cache)))
        self.assertEqual(info['StartInterval'], 3600)
        self.assertEqual(info['ProgramArguments'][2:], [str(self.cache.support / 'collector.py'), 'gc', '--hourly'])

    def test_opt_in_and_explicit_locations(self):
        command = ['bash', '-c', 'source scripts/ci/cache-env.sh; cypher_cache_enabled "$1"', 'cache']
        for pool, overrides, expected in (
                ('rust', {}, 0), ('rust', {'CI': 'true'}, 1), ('rust', {'CYPHER_BUILD_CACHE': '0'}, 1),
                ('rust', {'CARGO_TARGET_DIR': 'custom'}, 1), ('ios', {'IOS_TEST_DERIVED_DATA': 'custom'}, 1),
                ('ios', {'GITHUB_ACTIONS': 'true'}, 1), ('ios', {}, 0)):
            env = dict(HOME=str(self.home), CYPHER_BUILD_CACHE='1', PATH=os.environ['PATH'])
            env.update(overrides)
            self.assertEqual(subprocess.call(command + [pool], cwd=ROOT, env=env), expected)

    def script_env(self):
        self.cache.config.write_text(json.dumps(dict(low=3, critical=2, stop=1)))
        return dict(HOME=str(self.home), CYPHER_BUILD_CACHE='1', PYTHONDONTWRITEBYTECODE='1',
                    PATH=str(self.home) + ':' + os.environ['PATH'])

    def test_check_wraps_a_rust_stage_once_and_preserves_caller_target(self):
        env = self.script_env()
        stub = self.home / 'cargo'
        stub.write_text("""#!/bin/sh
echo "$CARGO_TARGET_DIR $CARGO_INCREMENTAL $CARGO_PROFILE_DEV_DEBUG" >> "$HOME/calls"
""")
        stub.chmod(0o700)
        command = ['bash', 'scripts/check.sh', 'rust-test']
        subprocess.check_output(command, cwd=ROOT, env=env)
        external = self.home / 'external'
        env.update(CARGO_TARGET_DIR=str(external), CARGO_INCREMENTAL='1', CARGO_PROFILE_DEV_DEBUG='full')
        subprocess.check_output(command, cwd=ROOT, env=env)
        self.assertEqual((self.home / 'calls').read_text().splitlines(),
                         [f"{self.cache.paths('verify')[0]} 0 0", f'{external} 1 full'])

    def test_dev_stages_one_copy_and_failure_keeps_previous_binary(self):
        env = self.script_env()
        stub = self.home / 'cargo'
        stub.write_text("""#!/bin/sh
set -eu
mkdir -p "$CARGO_TARGET_DIR/debug"
echo '#!/bin/sh' > "$CARGO_TARGET_DIR/debug/cypher"
echo 'echo ready' >> "$CARGO_TARGET_DIR/debug/cypher"
chmod +x "$CARGO_TARGET_DIR/debug/cypher"
""")
        stub.chmod(0o700)
        command = ['bash', 'scripts/build.sh', 'dev', 'sample']
        subprocess.check_output(command, cwd=ROOT, env=env)
        binary = self.home / '.cypher-development/sample/bin/cypher'
        self.assertEqual(subprocess.check_output([binary]).strip(), b'ready')
        stub.write_text('#!/bin/sh\nexit 9\n')
        self.assertEqual(subprocess.call(command, cwd=ROOT, env=env), 9)
        self.assertEqual(subprocess.check_output([binary]).strip(), b'ready')
        bad = subprocess.run(command[:-1] + ['../outside'], env=env, cwd=ROOT, capture_output=True)
        self.assertEqual(bad.returncode, 2)

    def test_kernel_lock_survives_the_wrapper_until_last_child_exits(self):
        with lock(self.cache.locks / 'dev') as fd:
            child = subprocess.Popen([sys.executable, '-c', 'import sys; sys.stdin.read()'],
                                     stdin=subprocess.PIPE, pass_fds=(fd,))
        try:
            with lock(self.cache.locks / 'dev') as contender:
                self.assertIsNone(contender)
        finally:
            child.communicate(timeout=10)
        with lock(self.cache.locks / 'dev') as contender:
            self.assertIsNotNone(contender)

    def test_ios_invocations_keep_smoke_and_packages_in_one_lease(self):
        calls = self.home / 'calls'
        stub = self.home / 'xcodebuild'
        stub.write_text('#!/bin/sh\necho "$*" >> "$HOME/calls"\n')
        stub.chmod(0o700)
        env = self.script_env()
        env['IOS_SIMULATOR'] = 'iPhone 17'
        subprocess.check_output(['bash', 'scripts/ci/ios-unit-tests.sh'], env=env, cwd=ROOT)
        lines = calls.read_text().splitlines()
        self.assertEqual(len(lines), 2)
        for line in lines:
            for path in self.cache.paths('ios'):
                self.assertIn(str(path), line)
        self.assertIn('test-without-building', lines[1])


if __name__ == '__main__':
    unittest.main()
