#!/usr/bin/env python3
"""Prepare the pinned upstream signaling source plus the small nearDesk compatibility patch."""
import argparse
from pathlib import Path
import shutil
import subprocess

SERVER_REVISION = '9bae9f2f39d92c4b4ba2e28e089da5071897b22e'
COMMON_REVISION = '83419b6549636ee39dacef7776c473f5802e08d6'


def run(*args, cwd=None):
    subprocess.run(args, cwd=cwd, check=True)


def prepare(destination):
    if destination.exists():
        raise ValueError('Choose a new destination; existing checkouts are never reset')
    run('git', 'clone', '--branch', '1.1.15', '--depth', '1',
        'https://github.com/rustdesk/rustdesk-server.git', str(destination))
    revision = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=destination, text=True).strip()
    if revision != SERVER_REVISION:
        raise ValueError('Upstream tag no longer resolves to the reviewed revision')
    run('git', 'submodule', 'update', '--init', '--depth', '1', cwd=destination)
    common = destination/'libs/hbb_common'
    revision = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=common, text=True).strip()
    if revision != COMMON_REVISION:
        raise ValueError('Unexpected shared protocol revision')
    here = Path(__file__).resolve().parent
    run('git', 'apply', str(here/'server.patch'), cwd=destination)
    run('git', 'apply', str(here/'protocol.patch'), cwd=common)
    target = destination/'src/rendezvous_server'
    target.mkdir(exist_ok=True)
    shutil.copyfile(here/'direct_signaling.rs', target/'direct_signaling.rs')
    print(destination)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('destination', type=Path)
    prepare(parser.parse_args().destination.resolve())
