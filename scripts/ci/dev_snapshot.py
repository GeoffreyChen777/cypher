#!/usr/bin/env python3
"""Publish the exact Cargo output before releasing the dev pool; never run it in place."""

import argparse
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import time

from build_cache import Cache, atomic, checked, lock, private_dir


def revision():
    def git(*args):
        return subprocess.check_output(['git', *args], text=True).strip()
    return dict(checkout=str(Path.cwd()), commit=git('rev-parse', 'HEAD'),
                branch=git('branch', '--show-current'),
                dirty=bool(git('status', '--porcelain', '--untracked-files=normal')))


def install_binary(binary, dest):
    if not binary.is_file() or binary.is_symlink() or not os.access(binary, os.X_OK):
        raise ValueError(f'not an executable: {binary}')
    fd, tmp = tempfile.mkstemp(dir=dest)
    os.close(fd)
    try:
        shutil.copy2(binary, tmp)
        os.chmod(tmp, 0o700)
        os.replace(tmp, dest / binary.name)  # never truncate a running executable
    finally:
        if os.path.exists(tmp):
            os.unlink(tmp)


def publish(binary, directory, source, features, demo=False):
    dest = private_dir(directory / 'bin')
    if demo:
        install_binary(binary.parent / 'examples/rpc_probe', dest)
    install_binary(binary, dest)
    atomic(dest / 'build.json', json.dumps(dict(source, features=features, built=time.time()), indent=2) + '\n')


def launcher(directory):
    return dict(Label='app.letscypher.dev.' + directory.name,
                ProgramArguments=[str(directory / 'bin/cypher')], WorkingDirectory=str(directory),
                RunAtLoad=True, KeepAlive=False, ProcessType='Interactive',
                LimitLoadToSessionType='Aqua', AbandonProcessGroup=True,
                StandardOutPath=str(directory / 'logs/launch.out'),
                StandardErrorPath=str(directory / 'logs/launch.err'),
                EnvironmentVariables=dict(HOME=str(Path.home()),
                    PATH='/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin',
                    CYPHER_PROFILE='local', CYPHER_AUTO_UPDATE='0',
                    CYPHER_ENGINE_DATA_DIR=str(directory), CYPHER_DATA_DIR=str(directory)))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=['dev', 'launch', 'pair', 'demo'])
    parser.add_argument('name', nargs='?')
    parser.add_argument('--features', choices=['development', 'development,dev-capture'], default='development')
    parser.add_argument('--migration', action='store_true')
    args = parser.parse_args()
    name = args.name or ('build-preview' if args.action == 'dev' else '')
    demo = args.action == 'demo'
    if demo:
        name = 'demo-migration-build' if args.migration else 'demo-build'
        args.features = 'cypher/development' if args.migration else ''
    if not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9._-]{0,95}', name):
        parser.error('specify an instance name (letters, digits, dot, underscore or dash)')
    if args.action != 'pair' and name.startswith(('local-engine', 'local-ui', 'dev-engine', 'dev-ui')):
        parser.error('reserved name for paired instances')
    if args.action == 'launch' and sys.platform != 'darwin':
        parser.error('launch requires macOS')
    cache = Cache()
    cache.prepare()
    source = revision()
    directory = checked(Path.home().resolve() / '.cypher-development' / name)
    config = launcher(directory)
    domain = f'gui/{os.getuid()}'
    with lock(cache.locks / ('instance-' + name)) as acquired:
        if acquired is None:
            raise RuntimeError(f'{name} is already building')
        if directory.exists():
            owner = checked(directory / 'bin/build.json')
            if not owner.is_file() or json.loads(owner.read_text()).get('checkout') != source['checkout']:
                raise RuntimeError(f'refusing to overwrite an existing or unrelated instance: {directory}')
        if args.action == 'launch' and subprocess.run(
                ['launchctl', 'print', domain + '/' + config['Label']],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0:
            raise RuntimeError(f'{name} is already registered; use a new name')

        def snapshot(binary):
            if source != revision():
                raise RuntimeError('checkout changed during build; not publishing')
            publish(binary, private_dir(directory), source, args.features, demo)

        command = ['cargo', 'build', '--locked', '-p', 'cypher']
        if demo:
            command.extend(['--bin', 'cypher', '-p', 'cypher-rpc', '--example', 'rpc_probe'])
        if args.features:
            command.extend(['--features', args.features])
        code = cache.run('dev', command, snapshot)
        if code:
            return code
        print(f"{name}: {source['branch']} {source['commit'][:12]} -> {directory}/bin/cypher")
        if args.action == 'launch':
            private_dir(directory / 'logs')
            plist = directory / 'launch.plist'
            atomic(plist, plistlib.dumps(config).decode())
            subprocess.run(['launchctl', 'bootstrap', domain, str(plist)], check=True)
    return 0


if __name__ == '__main__':
    try:
        sys.exit(main())
    except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as error:
        sys.exit(f'dev snapshot: {error}')
