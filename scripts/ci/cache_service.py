#!/usr/bin/env python3
"""Install the hourly collector as this Mac user's LaunchAgent, not from a checkout."""

import argparse
import json
import os
from pathlib import Path
import plistlib
import subprocess
import sys

from build_cache import Cache, DEFAULTS, atomic, checked, lock, private_dir

LABEL = 'app.letscypher.build-cache'


def definition(cache):
    return {
        'Label': LABEL,
        'ProgramArguments': [sys.executable, '-I', str(cache.support / 'collector.py'), 'gc', '--hourly'],
        'StartInterval': 3600,
        'LowPriorityIO': True,
        'ProcessType': 'Background',
        'StandardOutPath': '/dev/null',
        'StandardErrorPath': str(cache.state / 'service.err'),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=('install', 'uninstall'))
    action = parser.parse_args().action
    if sys.platform != 'darwin' or os.getuid() == 0:
        parser.error('install as the logged-in macOS user, without sudo')
    cache = Cache()
    cache.prepare()
    domain = f'gui/{os.getuid()}'
    service = domain + '/' + LABEL
    agents = private_dir(Path.home().resolve() / 'Library/LaunchAgents')
    plist = checked(agents / (LABEL + '.plist'))
    worker = checked(cache.support / 'collector.py')
    with lock(cache.locks / 'install') as acquired:
        if acquired is None:
            raise RuntimeError('another installation is active')
        if plist.exists():
            args = plistlib.loads(plist.read_bytes()).get('ProgramArguments', [])
            if str(worker) not in args:
                raise RuntimeError(f'unrelated LaunchAgent: {plist}')
        loaded = subprocess.run(['launchctl', 'print', service], stdout=subprocess.DEVNULL,
                                stderr=subprocess.DEVNULL).returncode == 0
        if loaded and not plist.exists():
            raise RuntimeError('unknown service with the same label')
        if loaded:
            subprocess.run(['launchctl', 'bootout', service], check=True)
        if action == 'uninstall':
            if cache.config.exists():
                os.replace(cache.config, cache.support / 'config.disabled.json')
            for path in (plist, worker):
                if path.exists():
                    path.unlink()
            print('Disabled; retained cache, settings backup, logs and instances.')
            return
        atomic(worker, Path(__file__).with_name('build_cache.py').read_text())
        atomic(plist, plistlib.dumps(definition(cache)).decode())
        subprocess.run(['launchctl', 'bootstrap', domain, str(plist)], check=True)
        if not cache.config.exists():
            atomic(cache.config, json.dumps(DEFAULTS, indent=2) + '\n')
        print(f'{service}: hourly; settings: {cache.config}')


if __name__ == '__main__':
    try:
        main()
    except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as error:
        sys.exit(f'cache service: {error}')
