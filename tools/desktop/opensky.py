"""Use the same verified upstream source for Opensky's Windows controls and local CLI."""

import base64
import hashlib
import io
import json
from pathlib import Path, PurePosixPath
import tarfile
from urllib.request import urlopen
from zipfile import ZipFile, ZipInfo, ZIP_DEFLATED


REVISION = "555e01187c0e506b66cf186341f3ff167648475c"
SOURCE_SHA256 = "7b13561be8e89ea2fbf83329a0da778150a290d31d319ffb9d691d69aa7ca086"


def fetch(cache, name, url, algorithm, digest):
    path = cache / name
    if path.exists():
        data = path.read_bytes()
    else:
        with urlopen(url, timeout=60) as stream:
            data = stream.read()
    if hashlib.new(algorithm, data).digest() != digest:
        raise ValueError(f"Unexpected digest for {name}")
    if not path.exists():
        path.write_bytes(data)
    return io.BytesIO(data)


def source(cache):
    cache.mkdir(parents=True, exist_ok=True)
    return ZipFile(fetch(cache, f"opensky-{REVISION}.zip",
                         f"https://codeload.github.com/saadkamal/opensky/zip/{REVISION}",
                         "sha256", bytes.fromhex(SOURCE_SHA256)))


def windows_controls(cache):
    # Compile the pinned Add-Type body once, without spawning PowerShell at runtime.
    with source(cache) as repo:
        prefix = f"opensky-{REVISION}/"
        script = repo.read(prefix + "app/controls/windows.js")
        _, start, body = script.partition(b"-TypeDefinition @'\n")
        csharp, end, _ = body.partition(b"\n'@")
        if not start or not end or b"public sealed class ActiveWindow" not in csharp:
            raise ValueError("Unexpected Opensky Windows adapter format")
        # Use the same owner lifetime check for upstream hit tests and our UIA
        # paths. The Framework process snapshot can miss a visible Edge owner.
        lookup = (b"    using (var app = Process.GetProcessById(owner))\n"
                  b'      window = Identity(root, owner + ":" + app.StartTime.Ticks + ":" + handle);')
        if csharp.count(lookup) != 1:
            raise ValueError("Unexpected Opensky window identity lookup")
        csharp = csharp.replace(lookup, b'    window = Identity(root, owner + ":" + Desktop.RequireOwnerStart(owner) + ":" + handle);')
        (cache / "OpenSkyWindows.cs").write_bytes(csharp)
        (cache / "LICENSE").write_bytes(repo.read(prefix + "LICENSE"))


def runtime(cache):
    output = io.BytesIO()
    with source(cache) as repo, ZipFile(output, "w") as archive:
        def include(name, data):
            archive.writestr(ZipInfo(name), data, compress_type=ZIP_DEFLATED)

        prefix = f"opensky-{REVISION}/"
        # CLI local commands only. No Electron, provider clients, models or updaters.
        modules = ("commands gateway-url gnome i18n input-guard languages linux local-services "
                   "native providers shortcuts wayland windows-apps workflows controls/guard "
                   "controls/map controls/numbers headless/approve headless/capture headless/cli "
                   "headless/open headless/runner headless/target")
        for path in ["LICENSE", "package.json", "bin/opensky-cli.js", "app/phrases.json",
                     *(f"app/{name}.js" for name in modules.split())]:
            include(path, repo.read(prefix + path))
        packages = json.loads(repo.read(prefix + "package-lock.json"))["packages"]
        for module in ("koffi", "@koromix/koffi-win32-x64"):
            info = packages["node_modules/" + module]
            algo, digest = info["integrity"].split("-", 1)
            data = fetch(cache, module.split("/")[-1] + "-" + info["version"] + ".tgz",
                         info["resolved"], algo, base64.b64decode(digest))
            with tarfile.open(fileobj=data, mode="r:gz") as package:
                for item in package:
                    if not item.isfile():
                        continue
                    path = PurePosixPath(item.name).relative_to("package")
                    if ".." in path.parts or "\\" in item.name or ":" in item.name:
                        raise ValueError("Unexpected package path")
                    if (path.name == "package.json" or path.name.startswith("LICENSE")
                            or path.suffix in (".cjs", ".js", ".node")):
                        include(f"node_modules/{module}/{path}", package.extractfile(item).read())
    return output.getvalue()


if __name__ == "__main__":
    windows_controls(Path(__file__).resolve().parents[2] / "target" / "tmp" / "opensky")
