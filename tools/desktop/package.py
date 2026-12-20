"""Bundle the paired desktop client and the matching Windows worker after build.cmd."""

import argparse
import hashlib
import io
import json
import re
import struct
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZIP_STORED, ZipFile

import opensky


def package():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("peer", help="paired numeric NearDesk ID")
    parser.add_argument("computer", help="expected Windows computer name")
    args = parser.parse_args()
    if not re.fullmatch("[0-9]{6,16}", args.peer) or not re.fullmatch("[A-Za-z0-9][A-Za-z0-9-]{0,62}", args.computer):
        parser.error("Invalid peer or computer name")
    root = Path(__file__).resolve().parent
    output = root.parents[1] / "target" / "tmp"
    worker = (output / "NearDesk-Desktop.exe").read_bytes()
    # Reject stale console builds that would open Windows Terminal on the remote desktop.
    pe = struct.unpack_from("<I", worker, 0x3C)[0]
    if worker[pe:pe + 4] != b"PE\0\0" or struct.unpack_from("<H", worker, pe + 24 + 68)[0] != 2:
        raise ValueError("Rebuild the desktop worker with build.cmd (/target:winexe required)")
    sky = opensky.runtime(output / "opensky")
    with ZipFile(io.BytesIO(sky)) as runtime:
        version = json.loads(runtime.read("package.json"))["version"]
    target = dict(opensky_version=version, peer=args.peer, computer=args.computer, sha256=hashlib.sha256(worker).hexdigest(),
                  opensky=opensky.REVISION, runtime=hashlib.sha256(sky).hexdigest())
    archive = output / ("NearDesk-Desktop-" + args.computer + ".pyz")
    with ZipFile(archive, "w", compression=ZIP_DEFLATED) as bundle:
        bundle.writestr("target.json", json.dumps(target))
        bundle.writestr("desktop.exe", worker)
        bundle.writestr("opensky.zip", sky, compress_type=ZIP_STORED)
        bundle.write(root / "client.py", "__main__.py")
        bundle.write(root / "install.ps1", "install.ps1")
    print(archive)


if __name__ == "__main__":
    package()
