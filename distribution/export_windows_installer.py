"""Export a new local installer using the SHA-256 from the Windows build."""

import argparse
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile


def export(installer, destination, expected_sha256):
    if os.name != "nt":
        raise OSError("Windows is required to set the installer integrity label")
    if (not re.fullmatch(r"NearDesk-\d+\.\d+\.\d+-windows-x64(-r\d+)?-install\.exe", installer.name)
            or not installer.is_file() or installer.resolve() != installer.absolute()
            or not destination.is_dir() or destination.resolve() != destination.absolute()):
        raise ValueError("Unexpected installer or delivery directory")
    target = destination / installer.name
    if target.exists():
        raise FileExistsError(target)

    # A build tree may inherit a Low label. Protect an empty file before copying
    # bytes to it. Never relabel a running installer or the workspace itself.
    with tempfile.TemporaryDirectory(dir=installer.parent) as stage:
        pending = Path(stage) / installer.name
        pending.touch(exist_ok=False)
        icacls = Path(os.environ["SystemRoot"]) / "System32" / "icacls.exe"
        subprocess.run([icacls, pending, "/setintegritylevel", "M"], check=True,
                       stdout=subprocess.DEVNULL)
        with installer.open("rb") as source, pending.open("r+b") as output:
            shutil.copyfileobj(source, output)
            output.seek(0)
            if hashlib.file_digest(output, "sha256").hexdigest() != expected_sha256.lower():
                raise ValueError("Installer does not match the build SHA-256")
        # Windows rename fails if another release won the race to this name.
        pending.rename(target)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("installer", type=Path)
    parser.add_argument("sha256")
    args = parser.parse_args()
    export(args.installer, Path(__file__).resolve().parents[2] / "dist", args.sha256)
