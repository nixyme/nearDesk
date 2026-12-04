#!/usr/bin/env python3
"""Publish an existing signed NearDesk Windows release to the stable update feed."""
import argparse
import importlib
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys

WORKSPACE = Path(__file__).resolve().parents[2]
SSH_HOST = 'ubuntu@119.45.50.106'
REMOTE_ROOT = '/srv/neardesk/updates/stable'
PUBLIC_URL = 'https://119.45.50.106/neardesk/updates/stable'
WEBOTA_IDENTITY = (
    'projects/aifpv-workspace/protected/app-repo/main/WebOTA/'
    'local-secrets/ssh-backups/id_ed25519.webota-cloud.backup'
)


def release_input(value):
    is_version = re.fullmatch(r'\d+\.\d+\.\d+', value) is not None
    root = WORKSPACE / 'dist' / ('release-' + value) if is_version else Path(value).expanduser()
    root = root.resolve(strict=True)
    envelope = json.loads((root / 'manifest.json').read_bytes())
    manifest = json.loads(envelope['payload'])
    version, sequence = manifest['version'], manifest['sequence']
    if is_version and version != value:
        raise ValueError(f'release directory contains {version}, not requested version {value}')
    if type(sequence) is not int or sequence <= 0:
        raise ValueError('release sequence must be a positive integer')
    components = manifest['components']
    if (manifest['platform'] != 'windows-x86_64' or len(components) != 1
            or components[0]['kind'] != 'host'):
        raise ValueError('stable publication requires a signed Windows host release')
    files = components[0]['files']
    if not {'NearDesk.exe', 'neardesk.dll'} <= {entry['path'] for entry in files}:
        raise ValueError('stable publication requires the NearDesk application identity')
    return root, {'version': version, 'sequence': sequence, 'files': len(files)}


def identity_path(explicit=None):
    value = (explicit or os.environ.get('NEARDESK_PUBLISH_IDENTITY')
             or os.environ.get('WEBOTA_CLOUD_SSH_KEY'))
    path = Path(value).expanduser() if value else Path.home() / WEBOTA_IDENTITY
    if not path.is_file():
        raise ValueError(
            f'SSH identity unavailable: {path}. Restore the existing WebOTA credential '
            'or set NEARDESK_PUBLISH_IDENTITY / --identity to its path; do not paste key contents.'
        )
    return path.resolve(strict=True)


def preflight(identity):
    # Read-only: authenticate and inspect the exact destination used by deploy.py.
    source = f'''import json, os, shutil
from pathlib import Path
root = Path({REMOTE_ROOT!r})
if not root.is_dir() or not os.access(root, os.W_OK):
    raise SystemExit('stable publication directory is missing or not writable')
if not shutil.which('openssl'):
    raise SystemExit('server OpenSSL is unavailable')
latest = root / 'manifest.json'
result = {{'version': None, 'sequence': 0}}
if latest.exists():
    manifest = json.loads(json.loads(latest.read_bytes())['payload'])
    result = {{'version': manifest['version'], 'sequence': manifest['sequence']}}
print(json.dumps(result))
'''
    command = [
        'ssh', '-T', '-o', 'BatchMode=yes', '-o', 'StrictHostKeyChecking=yes',
        '-o', 'IdentitiesOnly=yes', '-o', 'ConnectTimeout=10', '-i', str(identity),
        SSH_HOST, 'python3 -c ' + shlex.quote(source),
    ]
    result = subprocess.run(command, capture_output=True, text=True, timeout=30)
    if result.returncode:
        raise ValueError('SSH preflight failed: ' + result.stderr.strip()[-2000:])
    return json.loads(result.stdout)


def publisher():
    tools = WORKSPACE / '工具' / 'update-server'
    if not (tools / 'deploy.py').is_file():
        raise ValueError(f'existing publication tool is missing: {tools / "deploy.py"}')
    sys.path.insert(0, str(tools))
    return importlib.import_module('deploy')


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('release', help='version (e.g. 1.5.154), or an existing signed release directory')
    parser.add_argument('--identity', help='override the existing WebOTA SSH key path')
    parser.add_argument('--check', action='store_true',
                        help='check release identity, SSH authentication and server access; publish nothing')
    args = parser.parse_args(argv)
    try:
        root, info = release_input(args.release)
        identity = identity_path(args.identity)
        deploy = publisher()
        remote = preflight(identity)
        if remote['sequence'] > info['sequence']:
            raise ValueError(
                f"server already has {remote['version']} / sequence {remote['sequence']}; "
                f"refusing older sequence {info['sequence']}"
            )
        if args.check:
            print(json.dumps({**info, 'checked': True, 'published': False,
                              'ssh': SSH_HOST, 'remote_root': REMOTE_ROOT,
                              'public_url': PUBLIC_URL, 'current_remote': remote}))
            return 0
        print(f"Publishing {info['version']} / sequence {info['sequence']} to {PUBLIC_URL}", file=sys.stderr)
        receipt = deploy.deploy(root, SSH_HOST, REMOTE_ROOT, PUBLIC_URL, identity)
        print(json.dumps({**info, **receipt}))
        return 0 if receipt.get('committed') and receipt.get('http_verified') else 1
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        print(f'Publication failed: {error}', file=sys.stderr)
        return 1


if __name__ == '__main__':
    raise SystemExit(main())
