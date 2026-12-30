#!/usr/bin/env python3
"""Local, opt-in build pools. No repository discovery, wildcard cleanup or daemon."""

import argparse
import contextlib
import hashlib
import fcntl
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import time

GIB = 1024 ** 3
DEFAULTS = dict(dev=15, verify=20, ios=8, low=40, critical=20, stop=10, jobs=2)
POOLS = ('dev', 'verify', 'ios')
# Only these paths under a registered, private pool may be evicted.
PARTS = {'dev': ('rust/dev',), 'verify': ('rust/verify',),
         'ios': ('ios/derived', 'ios/packages')}


def atomic(path, content):
    fd, tmp = tempfile.mkstemp(dir=path.parent)
    try:
        with os.fdopen(fd, 'w') as stream:
            stream.write(content)
        os.replace(tmp, path)
    finally:
        if os.path.exists(tmp):
            os.unlink(tmp)


def checked(path):
    """Never enter a symlink, including an ancestor of a managed path."""
    if path.resolve() != path or path.is_symlink():
        raise ValueError(f'not a physical cache path: {path}')
    return path


def private_dir(path):
    checked(path).mkdir(mode=0o700, parents=True, exist_ok=True)
    s = path.stat()
    if s.st_uid != os.getuid() or s.st_mode & 0o022:
        raise ValueError(f'not a private directory: {path}')
    return path


def size(path):
    if not checked(path).exists():
        return 0
    return int(subprocess.check_output(['du', '-sk', str(path)]).split()[0]) * 1024


@contextlib.contextmanager
def lock(path, wait=False, readonly=False):
    if readonly and not checked(path).exists():
        # No lease has ever been taken. A preview must not create files.
        yield -1
        return
    flags = os.O_RDONLY if readonly else os.O_CREAT | os.O_RDWR
    fd = os.open(checked(path), flags | os.O_NOFOLLOW, 0o600)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | (0 if wait else fcntl.LOCK_NB))
        except BlockingIOError:
            yield None
        else:
            yield fd
    finally:
        # Do not unlock explicitly: if a wrapper is killed a child still
        # holding the inherited descriptor must continue protecting its pool.
        os.close(fd)


def toolchain():
    # The workspace pins its compiler; a changed pin makes the old lane
    # a preferable victim, not a reason to clear a different active build.
    pin = Path('rust-toolchain.toml')
    if pin.is_file():
        return hashlib.sha256(pin.read_bytes()).hexdigest()
    return None


def pretty(n):
    return f'{n / GIB:.2f} GiB'


class Cache:
    def __init__(self, home=None):
        home = (home or Path.home()).resolve()
        self.root = home / 'Library/Caches/CypherBuild'
        self.support = home / 'Library/Application Support/CypherBuild'
        self.config = self.support / 'config.json'
        self.state = self.support / 'state'
        self.locks = self.support / 'locks'
        cfg = json.loads(checked(self.config).read_text()) if self.config.is_file() else {}
        if not isinstance(cfg, dict) or set(cfg) - DEFAULTS.keys():
            raise ValueError(f'unknown setting in {self.config}')
        self.cfg = {**DEFAULTS, **cfg}
        if (not all(type(v) is int and v > 0 for v in self.cfg.values())
                or not self.cfg['low'] > self.cfg['critical'] > self.cfg['stop']
                or self.cfg['jobs'] > 2):
            raise ValueError('expected positive GiB budgets, low > critical > stop and jobs <= 2')

    def prepare(self):
        for path in (self.root, self.support, self.state, self.locks):
            private_dir(path)

    def free(self):
        return shutil.disk_usage(self.root if self.root.exists() else self.root.parents[2]).free

    def paths(self, pool):
        return [checked(self.root / name) for name in PARTS[pool]]

    def record(self, pool):
        path = checked(self.state / (pool + '.json'))
        return json.loads(path.read_text()) if path.is_file() else {}

    def registered(self, pool, create=False):
        record = self.record(pool)
        ids = {}
        for path in self.paths(pool):
            if path.exists():
                info = path.stat()
                if (not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid()
                        or info.st_mode & 0o022 or info.st_dev != self.root.stat().st_dev
                        or [info.st_dev, info.st_ino] != record.get('ids', {}).get(path.name)):
                    raise ValueError(f'unregistered or replaced directory, leaving intact: {path}')
            elif create:
                info = private_dir(path).stat()
            else:
                continue
            ids[path.name] = [info.st_dev, info.st_ino]
        if create:
            record.update(ids=ids, used=time.time())
            self.save(pool, record)
        return record

    def save(self, pool, record):
        atomic(self.state / (pool + '.json'), json.dumps(record) + '\n')

    @contextlib.contextmanager
    def lease(self, pool):
        # Acquire pool before slot: two waiters for the same pool cannot
        # monopolize both slots. Never wait for a pool during collection.
        with lock(self.locks / pool, wait=True) as pool_fd:
            while True:
                for slot in ('slot-0', 'slot-1'):
                    with lock(self.locks / slot) as slot_fd:
                        if slot_fd is not None:
                            yield (pool_fd, slot_fd)
                            return
                time.sleep(0.25)

    def log(self, message):
        path = checked(self.state / 'gc.log')
        if path.exists() and path.stat().st_size >= 512 * 1024:
            os.replace(path, self.state / 'gc.log.1')
        with path.open('a') as log:
            print(time.strftime('%Y-%m-%dT%H:%M:%S%z'), message, file=log)

    def collect(self, *, dry=False, status=False, hourly=False, quiet=False, pin=None):
        dry = dry or status
        if not dry:
            self.prepare()
        with contextlib.ExitStack() as stack:
            if stack.enter_context(lock(self.locks / 'gc', readonly=dry)) is None:
                if not quiet:
                    print('GC already running; nothing changed')
                return
            free = self.free()
            cfg = self.cfg
            last = checked(self.state / 'full-scan')
            low = free < cfg['low'] * GIB
            daily = not last.exists() or time.time() - last.stat().st_mtime >= 86400
            records, sizes, idle = {}, {}, []
            for pool in POOLS:
                handle = stack.enter_context(lock(self.locks / pool, readonly=dry))
                if handle is None:
                    records[pool] = self.record(pool)
                    sizes[pool] = records[pool].get('bytes', 0)
                    continue
                idle.append(pool)
                records[pool] = self.registered(pool)
                if hourly and not daily and 'bytes' in records[pool]:
                    sizes[pool] = records[pool]['bytes']
                else:
                    sizes[pool] = sum(size(path) for path in self.paths(pool))
            if not quiet:
                print(f'{self.root}  free: {pretty(free)}')
                for pool in POOLS:
                    activity = 'idle' if pool in idle else 'busy (last recorded size)'
                    print(f'{pool:7} {pretty(sizes[pool])} / {cfg[pool]} GiB  {activity}')
                print('Total:', pretty(sum(sizes.values())))
            if status:
                print('Last full scan:', time.ctime(last.stat().st_mtime) if last.exists() else 'never')
            budget = (cfg['dev'] + cfg['verify']) * GIB
            rust_size = sizes['dev'] + sizes['verify']
            goal = budget * 0.8 if rust_size > budget else budget
            critical = free < cfg['critical'] * GIB

            def priority(p):
                old = pin and p != 'ios' and records[p].get('pin') not in (pin, None)
                return (not old, records[p].get('used', 0))

            by_age = sorted(idle, key=priority)
            # Never pick apart fingerprints or individual dependency files.
            # Prefer reusable dependency and SwiftPM caches over incremental
            # sessions, then discard whole idle trees in last-used order.
            candidates = [(p, self.paths(p)[0] / 'debug/incremental')
                          for p in by_age if p != 'ios']
            candidates += [(p, path) for p in by_age for path in self.paths(p)]
            removed = {}
            for pool, path in candidates:
                # A warm pool below its own budget isn't idle just because
                # its lock was released milliseconds ago. Avoid a rebuild
                # loop on a machine temporarily under the low watermark.
                cold = time.time() - records[pool].get('used', 0) >= 3600
                pressure = critical or (cold and free < cfg['low'] * GIB)
                over = sizes[pool] > cfg[pool] * GIB
                if not (pressure or over or (pool != 'ios' and rust_size > goal)):
                    continue
                if not checked(path).exists():
                    continue
                self.registered(pool)
                if path.is_mount() or path.stat().st_dev != self.root.stat().st_dev:
                    raise ValueError(f'refusing a mounted cache path: {path}')
                amount = size(path)
                if dry:
                    amount -= sum(n for child, n in removed.items() if path in child.parents)
                if amount <= 0:
                    continue
                reason = 'disk pressure' if pressure else 'pool budget'
                message = f'{path.relative_to(self.root)}: {pretty(amount)} ({reason})'
                if not quiet:
                    print('Would evict' if dry else 'Evict', message)
                if not dry:
                    if not shutil.rmtree.avoids_symlink_attacks:
                        raise RuntimeError('safe directory deletion unavailable')
                    shutil.rmtree(path)
                    self.log(f'evicted {message}')
                removed[path] = amount
                sizes[pool] = max(0, sizes[pool] - amount)
                if pool != 'ios':
                    rust_size = sizes['dev'] + sizes['verify']
                free = free + amount if dry else self.free()
            if status:
                print('Planned reclamation:', pretty(sum(removed.values())))
            if not dry:
                for pool in idle:
                    if records[pool]:
                        self.save(pool, {**records[pool], 'bytes': sizes[pool]})
                if daily:
                    last.touch()
                if removed or hourly or low:
                    self.log(f'free={pretty(free)} busy={sorted(set(POOLS) - set(idle))} evictions={len(removed)}')
            if free < cfg['low'] * GIB and not dry:
                print(f'Build cache: {pretty(free)} available; only idle managed pools can be reclaimed.', file=sys.stderr)

    def run(self, pool, command, publish=None):
        self.prepare()
        pin = toolchain() if pool != 'ios' else None
        if self.free() < self.cfg['low'] * GIB:
            self.collect(quiet=True, hourly=True, pin=pin)
        with self.lease(pool) as handles:
            available = self.free()
            if available < self.cfg['critical'] * GIB:
                severity = 'emergency' if available < self.cfg['stop'] * GIB else 'low space'
                raise RuntimeError(f'{severity}: {pretty(available)} free; refusing a new {pool} build')
            record = self.registered(pool, create=True)
            paths = self.paths(pool)
            env = dict(os.environ)
            if pool == 'ios':
                env.update(IOS_TEST_DERIVED_DATA=str(paths[0]), CYPHER_SPM_CACHE=str(paths[1]))
            else:
                target = str(paths[0])
                env.update(CARGO_TARGET_DIR=target, CARGO_BUILD_BUILD_DIR=target,
                           CARGO_INCREMENTAL='1' if pool == 'dev' else '0',
                           CARGO_PROFILE_DEV_DEBUG='line-tables-only' if pool == 'dev' else '0',
                           CARGO_PROFILE_TEST_DEBUG='0', CARGO_BUILD_JOBS=str(self.cfg['jobs']))
            try:
                result = subprocess.run(command, env=env, pass_fds=handles)
                if not result.returncode and publish:
                    publish(paths[0] / 'debug/cypher')
            finally:
                record.update(used=time.time(), bytes=sum(size(p) for p in paths), pin=pin)
                self.save(pool, record)
        self.collect(hourly=True, quiet=True, pin=pin)
        return result.returncode


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='action', required=True)
    sub.add_parser('status')
    gc = sub.add_parser('gc')
    gc.add_argument('--dry-run', action='store_true')
    gc.add_argument('--hourly', action='store_true')
    run = sub.add_parser('run')
    run.add_argument('pool', choices=POOLS)
    run.add_argument('command', nargs=argparse.REMAINDER)
    args = parser.parse_args()
    cache = Cache()
    if args.action == 'status':
        cache.collect(status=True)
    elif args.action == 'gc':
        cache.collect(dry=args.dry_run, hourly=args.hourly)
    else:
        if not args.command:
            parser.error('run needs a command')
        if args.pool != 'ios' and any(a.split('=')[0] in ('--target-dir', '--build-dir', '--artifact-dir')
                                      for a in args.command):
            parser.error('managed builds cannot override artifact directories')
        return cache.run(args.pool, args.command)
    return 0


if __name__ == '__main__':
    try:
        sys.exit(main())
    except (OSError, ValueError, RuntimeError) as error:
        sys.exit(f'build cache: {error}')
