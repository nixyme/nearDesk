#!/usr/bin/env python3
"""Render the download page exclusively from a verified release installer."""
import argparse
from datetime import date
import hashlib
from pathlib import Path
import re

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('installer', type=Path)
parser.add_argument('output', type=Path)
parser.add_argument('--date', default=date.today().isoformat())
args = parser.parse_args()
match = re.fullmatch(r'NearDesk-(\d+\.\d+\.\d+)-windows-x64-install\.exe', args.installer.name)
if not match or not args.installer.is_file():
    parser.error('expected a NearDesk Windows installer with a release version in its name')
digest = hashlib.sha256()
with args.installer.open('rb') as source:
    for chunk in iter(lambda: source.read(1024 * 1024), b''):
        digest.update(chunk)
values = {
    'INSTALLER': args.installer.name,
    'VERSION': match[1],
    'SIZE_MB': f'{args.installer.stat().st_size / 1024 / 1024:.1f}',
    'DATE': date.fromisoformat(args.date).strftime('%Y.%m.%d'),
    'SHA256': digest.hexdigest(),
}
page = (Path(__file__).parent / 'site/index.html').read_text(encoding='utf-8')
for name, value in values.items():
    page = page.replace('{{' + name + '}}', value)
if '{{' in page:
    raise ValueError('unresolved download page field')
args.output.write_text(page, encoding='utf-8')
print(values['SHA256'])
