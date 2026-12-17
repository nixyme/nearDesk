"""Control a selected Windows application through a paired NearDesk connection."""

import argparse
import base64
from concurrent.futures import ThreadPoolExecutor, TimeoutError as Deadline
import hashlib
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path
from zipfile import ZipFile


def near_desk(peer):
    if os.name == "nt":
        root = Path(os.environ["ProgramFiles"])
    else:
        root = Path("/mnt/c/Program Files")
    return [str(root / "NearDesk/NearDesk.exe"), "--agent", "ssh-run", peer, "windows", "neardesk"]


def install(bundle, client, host, digest, runtime):
    data = bundle.read("desktop.exe")
    sky = bundle.read("opensky.zip")
    if hashlib.sha256(data).hexdigest() != digest or hashlib.sha256(sky).hexdigest() != runtime:
        raise ValueError("Packaged component hash mismatch")
    # Use Node's binary stdin. Console.ReadLine can block on large redirected Windows SSH streams.
    installer = bundle.read("install.ps1")
    script = rf"""
        $ErrorActionPreference='Stop'
        $ProgressPreference='SilentlyContinue'
        if ($env:COMPUTERNAME -ne '{host}') {{ throw 'Wrong computer' }}
        $proc = [Diagnostics.ProcessStartInfo]::new("$env:ProgramFiles\nodejs\node.exe", '-e "process.stdin.pipe(process.stdout)"')
        $proc.UseShellExecute = $false
        $proc.RedirectStandardOutput = $true
        $proc.EnvironmentVariables.Remove('NODE_OPTIONS')
        $proc.EnvironmentVariables.Remove('NODE_COMPILE_CACHE')
        $child = [Diagnostics.Process]::Start($proc)
        $buffer = [IO.MemoryStream]::new()
        $child.StandardOutput.BaseStream.CopyTo($buffer)
        if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) {{ throw 'Transfer incomplete' }}
        $buffer.Position = 0
        $inputData = [IO.BinaryReader]::new($buffer)
        $code = $inputData.ReadBytes({len(installer)})
        if ([BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash($code)).Replace('-','') -ne
            '{hashlib.sha256(installer).hexdigest()}') {{ throw 'Installer transfer mismatch' }}
        & ([ScriptBlock]::Create([Text.Encoding]::UTF8.GetString($code))) '{digest}' '{runtime}' {len(data)}
    """.encode("utf-16-le")
    command = client + ["powershell.exe", "-NoProfile", "-NonInteractive",
                        "-EncodedCommand", base64.b64encode(script).decode("ascii")]
    payload = installer + data + sky
    completed = subprocess.run(command, input=payload, stdout=subprocess.PIPE, timeout=30, check=True)
    if completed.stdout.strip() != f"verified {host} {digest} {runtime}".encode("ascii"):
        raise ValueError("Missing remote verification")
    print(completed.stdout.decode("ascii").strip())


def main():
    with ZipFile(sys.argv[0]) as bundle:
        target = json.loads(bundle.read("target.json"))
        peer, host, digest, runtime = (target[k] for k in ("peer", "computer", "sha256", "runtime"))
        if (not re.fullmatch("[0-9]{6,16}", peer) or not re.fullmatch("[A-Za-z0-9][A-Za-z0-9-]{0,62}", host)
                or not all(re.fullmatch("[0-9a-f]{64}", h) for h in (digest, runtime))):
            raise ValueError("Invalid target")
        parser = argparse.ArgumentParser(description=f"{__doc__} Target: {host} ({peer}).",
            formatter_class=argparse.RawDescriptionHelpFormatter,
            epilog="""Use the process name without .exe to list windows. Add a window ID to list controls.
Pass a JSON array of steps, e.g. [{"op":"read","id":"CalculatorResults"}].
  [{"op":"status"}]                          foreground, minimized, unlocked, idleSeconds, reason
  [{"op":"activate","minIdleSeconds":60}]    request foreground once, only if unlocked and idle
Use either operation alone. The idle floor and default are 60 seconds. Check foreground and
reason before continuing. Windows can refuse activation. No automatic retry or new window.
Use --include-minimized APP or {"app":"APP","includeMinimized":true} for window discovery.
  [{"op":"controls","name":"Refresh"}]        bounded OpenSky foreground map, optional exact name
  [{"op":"click","name":"Refresh","control":"<control>"}] recheck and invoke this button
OpenSky controls can be partial. For repeated data rows, use rows and the row/key pair.
  [{"op":"rows","offset":-10}]                 last 10 visible lines
  [{"op":"rows","text":"Invoice","limit":20}] filter by substring, then page
  [{"op":"read","row":"<row>","name":"Open"}] exact visible label within a row
  [{"op":"click","row":"<row>","key":"2.3"}]  invoke the verified control
  [{"op":"scroll","row":"<row>","key":"2.3","text":"down"}]
Use next as the next offset until null. The default rows limit is 40, maximum 200.
On the same --stdio connection, reuse the returned snapshot for up to 50 seconds:
  [{"op":"rows","snapshot":"<snapshot>","text":"Invoice","offset":0}]
Omit snapshot for live data. Click and scroll always recheck the live row.
Each cell has a UIA child path (key) and screen rect [left, top, width, height].
Use the returned row with name, optional type, or key. Refresh rows after changes.
Use inspect with a nonnegative offset and limit for legacy controls (default 80).
Other operations include select, toggle, set, focus, findText, clickText, type, press, scroll.
Use id or exact name for controls, text for OCR, expect before replacing a value.
OpenSky uses text for focused typing, navigation keys (ctrl+a, tab, end) and scroll (up/down).
Use --stdio for private input. If a connection fails, check the result before retrying.""")
        mode = parser.add_mutually_exclusive_group()
        mode.add_argument("--install", action="store_true", help="install and verify the paired worker and OpenSky CLI on D:")
        mode.add_argument("--open", metavar="APP", help='launch calculator, notepad, files, settings, edge, word, excel or vscode via OpenSky')
        mode.add_argument("--stdio", action="store_true", help='one JSON batch per line, e.g. {"app":"CalculatorApp"} or {"open":"calculator"}. Stops on error.')
        mode.add_argument("--include-minimized", action="store_true", help="include minimized windows when listing an app")
        parser.add_argument("app", nargs="?")
        parser.add_argument("window", nargs="?")
        parser.add_argument("steps", nargs="?")
        args = parser.parse_args()
        if (args.install or args.stdio or args.open is not None) and args.app:
            parser.error("Use one mode at a time")
        if args.include_minimized and (not args.app or args.window):
            parser.error("Use --include-minimized with just the process name")
        client = near_desk(peer)
        if args.install:
            install(bundle, client, host, digest, runtime)
            return 0
        if not args.stdio and not args.app and args.open is None:
            parser.print_help()
            return 0
    command = client + [rf"D:\NearDesk-Tools\Desktop-{digest}.exe", "--bridge", host, digest, runtime]
    request = {"open": args.open} if args.open is not None else {"app": args.app}
    if args.include_minimized:
        request["includeMinimized"] = True
    if args.window:
        request.update(window=args.window, steps=json.loads(args.steps) if args.steps else [{"op": "inspect"}])
    requests = (json.loads(line) for line in sys.stdin.buffer) if args.stdio else [request]
    return run(command, host, requests)


def close(session):
    if session is None:
        return
    with session:
        try:
            session.stdin.close()
            session.wait(timeout=5)
        except (OSError, subprocess.TimeoutExpired):
            session.kill()
            raise


def exchange(session, payload):
    session.stdin.write(payload)
    session.stdin.flush()
    return session.stdout.readline()


def response_timeout(request):
    # Allow for launching the interactive worker (15s), its bounded UIA budget
    # (45s for one scan, 90s for multiple scans), and 5s for the SSH transport.
    steps = request.get("steps") if isinstance(request, dict) else None
    if isinstance(steps, list) and any(isinstance(s, dict) and (
            s.get("op") == "inspect" or s.get("row") is not None or
            (s.get("op") == "rows" and s.get("snapshot") is None)) for s in steps):
        return 110
    return 35


def run(command, host, requests):
    session = None
    started = last = 0
    with ThreadPoolExecutor(max_workers=1) as io:
        try:
            for request in requests:
                payload = (json.dumps(request, ensure_ascii=False) + "\n").encode("utf-8")
                if len(payload) > 16384:
                    raise ValueError("Request exceeds 16 KiB")
                # Renew only between acknowledged requests. Never replay a possibly applied action.
                now = time.monotonic()
                timeout = response_timeout(request)
                if session is None or now - last > 55 or now - started + timeout > 300:
                    close(session)
                    session = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
                    started = now
                try:
                    line = io.submit(exchange, session, payload).result(timeout=timeout)
                except Deadline:
                    session.kill()
                    raise subprocess.TimeoutExpired(command, timeout) from None
                if not line:
                    raise ValueError("No response. Operation status unknown. Inspect before retrying.")
                reply = json.loads(line)
                if reply.get("host", "").casefold() != host.casefold():
                    raise ValueError("Unexpected response host")
                sys.stdout.buffer.write(line)
                sys.stdout.buffer.flush()
                if reply.get("ok") is not True:
                    return 2
                last = time.monotonic()
        finally:
            close(session)
        return session.returncode if session is not None else 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except subprocess.TimeoutExpired:
        sys.exit("Timed out. Check the remote result before retrying.")
    except subprocess.CalledProcessError as exc:
        sys.exit(f"Installation failed with exit code {exc.returncode}.")
    except (OSError, ValueError) as exc:
        sys.exit(str(exc))
