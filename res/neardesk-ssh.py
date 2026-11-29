"""NearDesk's installed WSL adapter for stock OpenSSH and scp."""
import base64
import contextlib
import fcntl
import fnmatch
import glob
import json
import os
from pathlib import Path
import re
import shlex
import stat
import subprocess
import sys
import tempfile


SSH = Path.home() / ".ssh"
ROOT = SSH / "neardesk"
INCLUDE = b"Include ~/.ssh/neardesk/contacts.conf\n"
PEER = re.compile(r"[A-Za-z0-9_-]{1,128}", re.ASCII)
CERT = "ssh-ed25519-cert-v01@openssh.com"


def atomic(path, data):
    if path.is_symlink():
        raise ValueError("Unexpected link at " + str(path))
    if path.exists() and path.read_bytes() == data:
        return
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as stream:
        tmp = Path(stream.name)
        try:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
            os.replace(tmp, path)
        finally:
            tmp.unlink(missing_ok=True)


def quoted(value):
    # OpenSSH expands percent/dollar tokens even inside double quotes.
    if any(ord(c) < 32 or c in '"\\%$' for c in str(value)):
        raise ValueError("Unsupported OpenSSH path")
    return '"' + str(value) + '"'


def command(path):
    return shlex.quote(str(path))


def keygen():
    key = ROOT / "id_ed25519"
    if not key.exists():
        with tempfile.TemporaryDirectory(dir=ROOT) as tmp:
            candidate = Path(tmp) / "id"
            subprocess.run(["/usr/bin/ssh-keygen", "-q", "-t", "ed25519", "-N", "",
                            "-C", "NearDesk", "-f", candidate], check=True, stdin=subprocess.DEVNULL)
            os.link(candidate, key)
    info = key.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
        raise ValueError("Unsafe SSH private key")
    return subprocess.check_output(["/usr/bin/ssh-keygen", "-y", "-P", "", "-f", key], stdin=subprocess.DEVNULL)


def personal_hosts(path, depth=0):
    if depth > 16:
        raise ValueError("Too many nested SSH Includes")
    patterns = []
    if not path.exists():
        return patterns
    for line in path.read_text(encoding="utf-8-sig").splitlines():
        directive = re.match(r"^\s*(host|include|match)(?:\s*=\s*|\s+)(.*)$", line, re.I)
        if not directive:
            continue
        key, args = directive.group(1).lower(), shlex.split(directive.group(2), comments=True)
        if key == "include":
            for item in args:
                if item == "~/.ssh/neardesk/contacts.conf" or Path(item) == ROOT / "contacts.conf":
                    continue
                pattern = SSH / Path(item).expanduser()
                for child in glob.iglob(str(pattern)):
                    patterns.extend(personal_hosts(Path(child), depth + 1))
        elif key == "host":
            patterns.extend(s.lower() for s in args if s != "*" and not s.startswith("!"))
        else:
            for condition, value in zip(args, args[1:]):
                if condition.lower() in ("host", "originalhost"):
                    patterns.extend(s.lower() for s in value.split(",") if not s.startswith("!"))
    return patterns


def install(exe):
    if not Path(exe).is_absolute():
        raise ValueError("Expected an absolute NearDesk executable")
    contacts = json.loads(subprocess.check_output([exe, "--agent", "ssh-contact-aliases"], timeout=20))
    if not isinstance(contacts, dict) or any(not isinstance(p, str) or not PEER.fullmatch(p) for p in contacts):
        raise ValueError("Invalid NearDesk contacts")
    helper = ROOT / "client.py"
    atomic(helper, Path(__file__).read_bytes())
    atomic(ROOT / "program", exe.encode())
    keygen()
    conf = SSH / "config"
    rules = []
    for peer, contact in sorted(contacts.items()):
        refresh = "/usr/bin/python3 " + command(helper) + " prepare " + peer
        include = f'  Include ~/.ssh/neardesk/{peer}.conf'
        rules.extend([f'Match originalhost nd-{peer} exec {quoted(refresh)}', include])
        if contact["windows"]:
            for short in contact["names"]:
                if not re.fullmatch(r"[a-z0-9][a-z0-9_-]{0,62}", short) or short.startswith("nd-"):
                    raise ValueError("Invalid NearDesk shortcut")
                rules.extend([f'Match originalhost {short} exec {quoted(refresh + " " + short)}', include])
    rules.append("Host *")
    atomic(ROOT / "contacts.conf", ("\n".join(rules) + "\n").encode())
    for stale in ROOT.glob("*.route"):
        stale.unlink()
    existing = conf.read_bytes() if conf.exists() else b""
    if not existing.startswith(INCLUDE):
        atomic(conf, INCLUDE + existing)


def checked_key(value, kind):
    alg, blob = value.split()
    if alg != kind or len(blob) > 8192:
        raise ValueError("Unexpected SSH key")
    data = base64.b64decode(blob, validate=True)
    if not data.startswith(len(kind).to_bytes(4, "big") + kind.encode()):
        raise ValueError("Unexpected SSH key encoding")
    return alg + " " + blob


def write_route(peer):
    exe = (ROOT / "program").read_text()
    output = subprocess.run([exe, "--agent", "ssh-certificate", peer], input=keygen(),
                            stdout=subprocess.PIPE, timeout=30, check=True)
    grant = json.loads(output.stdout)
    user, port = grant["user"], grant["port"]
    if (not isinstance(user, str) or not user or user != user.strip() or user.startswith('-')
            or len(user) > 256 or any(ord(c) < 32 or c in ',*?!"\\%$' for c in user)
            or type(port) is not int or not 1 <= port <= 65535):
        raise ValueError("Invalid SSH account or port")
    alias = "nd-" + peer.encode().hex() + "-windows-" + str(port)
    if grant["alias"] != alias:
        raise ValueError("Certificate response belongs to a different service")
    host = checked_key(grant["host_key"], "ssh-ed25519")
    cert = checked_key(grant["certificate"], CERT)
    hosts = ROOT / (peer + ".hosts")
    line = (alias + " " + host + "\n").encode()
    if hosts.exists() and hosts.read_bytes() != line:
        raise ValueError("NearDesk SSH host key changed")
    atomic(hosts, line)
    certificate = ROOT / (peer + "-cert.pub")
    atomic(certificate, (cert + "\n").encode())
    # The Windows executable owns NearDesk routing; SSH authentication stays in WSL.
    proxy = command(exe) + " --agent ssh-proxy " + peer + " windows auto"
    config = ["User " + quoted(user), f"Port {port}", "Hostname 127.0.0.1", f"HostKeyAlias {alias}",
              "IdentityFile " + quoted(ROOT / "id_ed25519"), "CertificateFile " + quoted(certificate),
              "UserKnownHostsFile " + quoted(hosts), "GlobalKnownHostsFile none", "UpdateHostKeys no",
              "StrictHostKeyChecking yes", "IdentitiesOnly yes", "PreferredAuthentications publickey",
              "BatchMode yes", "ProxyCommand " + proxy]
    atomic(ROOT / (peer + ".conf"), ("\n".join(config) + "\n").encode())


def reserved(name):
    return any(fnmatch.fnmatchcase(name, pattern) for pattern in personal_hosts(SSH / "config"))


def prepare(peer, shortcut=None):
    """Write the route for the connection OpenSSH is about to make.

    A shortcut named in the user's own config belongs to that config, so the
    Match carrying it must fail rather than take the name over.  Every other
    failure still writes a route that refuses the connection: the Match then
    succeeds and OpenSSH never falls through to a different destination.
    """
    if not PEER.fullmatch(peer) or (shortcut is not None and not PEER.fullmatch(shortcut)):
        raise ValueError("Invalid NearDesk contact")
    if shortcut is not None:
        try:
            taken = reserved(shortcut)
        except (OSError, ValueError):
            taken = True
        if taken:
            sys.exit(1)
    try:
        write_route(peer)
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as exc:
        print("NearDesk SSH: " + str(exc), file=sys.stderr)
        atomic(ROOT / (peer + ".conf"),
               b"ProxyCommand /bin/false\nBatchMode yes\n")


def main(args):
    os.umask(0o077)
    if args[:1] == ["install"] and len(args) == 2:
        action = install
    elif args[:1] == ["prepare"] and 2 <= len(args) <= 3:
        action = prepare
    else:
        raise ValueError("Expected install PROGRAM or prepare CONTACT [SHORTCUT]")
    SSH.mkdir(mode=0o700, exist_ok=True)
    ROOT.mkdir(mode=0o700, exist_ok=True)
    for directory in (SSH, ROOT):
        info = directory.stat()
        if directory.is_symlink() or info.st_uid != os.getuid() or info.st_mode & 0o022:
            raise ValueError("Unsafe SSH directory: " + str(directory))
    if (SSH / "config").is_symlink():
        raise ValueError("Unexpected link at SSH config")
    with contextlib.closing(os.fdopen(os.open(ROOT / "lock", os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600), "r+b")) as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        action(*args[1:])


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as exc:
        sys.exit("NearDesk SSH: " + str(exc))
