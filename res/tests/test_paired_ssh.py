"""Exercise the installed WSL adapter with stock OpenSSH and isolated sshd instances."""
import importlib.util
import json
import os
from pathlib import Path
import pwd
import shutil
import socket
import subprocess
import tempfile
import time
import unittest


SOURCE = Path(__file__).resolve().parents[1] / "neardesk-ssh.py"
FAKE = '''#!/usr/bin/python3
import json, os, select, socket, subprocess, sys, tempfile
from pathlib import Path
Path(__file__).with_suffix(".calls").open("a").write(" ".join(sys.argv[2:]) + "\\n")
state = json.loads(Path(__file__).with_suffix(".json").read_text())
op = sys.argv[2]
if op == "ssh-contact-aliases":
    print(json.dumps({state["peer"]: {"windows": True, "names": ["pc9950"]}}))
elif op == "ssh-certificate":
    if state.get("revoked"):
        sys.exit(1)
    with tempfile.TemporaryDirectory() as tmp:
        public = Path(tmp) / "login.pub"
        public.write_bytes(sys.stdin.buffer.read())
        subprocess.run(["/usr/bin/ssh-keygen", "-q", "-s", state["ca"], "-I", "test",
                        "-n", state["user"], "-V", "-30s:+2m", "-O", "clear", str(public)], check=True)
        state["certificate"] = " ".join(public.with_name("login-cert.pub").read_text().split()[:2])
    print(json.dumps(state))
elif op == "ssh-proxy":
    with socket.create_connection(("127.0.0.1", state["port"])) as stream:
        inputs = [0, stream]
        while stream in inputs:
            ready, _, _ = select.select(inputs, [], [])
            for source in ready:
                data = os.read(0, 65536) if source == 0 else stream.recv(65536)
                if data:
                    stream.sendall(data) if source == 0 else os.write(1, data)
                elif source == 0:
                    inputs.remove(0)
                    stream.shutdown(socket.SHUT_WR)
                else:
                    inputs.remove(stream)
else:
    sys.exit(2)
'''


def run(*args, check=True, **kwargs):
    result = subprocess.run([str(a) for a in args], stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, timeout=30, **kwargs)
    if check and result.returncode:
        raise AssertionError(result.stderr.decode(errors="replace"))
    return result


@unittest.skipUnless(shutil.which("sshd") and shutil.which("ssh-keygen"), "OpenSSH server required")
class PairedSsh(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="neardesk-ssh-")
        self.addCleanup(self.tmp.cleanup)
        self.base = Path(self.tmp.name)
        self.user = pwd.getpwuid(os.getuid()).pw_name
        self.nodes = [self.server("a"), self.server("b")]
        self.clients = [self.client("a", self.nodes[1]), self.client("b", self.nodes[0])]

    def server(self, name):
        root = self.base / (name + "-server")
        root.mkdir(mode=0o700)
        for key in ("host", "ca"):
            run("ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", root / key)
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        config = root / "sshd_config"
        config.write_text(f'''ListenAddress 127.0.0.1
Port {port}
HostKey {root}/host
PidFile {root}/pid
TrustedUserCAKeys {root}/ca.pub
AuthorizedKeysFile none
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
StrictModes yes
Subsystem sftp internal-sftp
LogLevel VERBOSE
''')
        log = open(root / "sshd.log", "wb")
        self.addCleanup(log.close)
        daemon = subprocess.Popen([shutil.which("sshd"), "-D", "-e", "-f", str(config)],
                                  stdout=subprocess.DEVNULL, stderr=log)
        def stop():
            if daemon.poll() is None:
                daemon.terminate()
            daemon.wait(timeout=5)
        self.addCleanup(stop)
        deadline = time.monotonic() + 5
        while True:
            if daemon.poll() is not None:
                self.fail((root / "sshd.log").read_text())
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=0.1):
                    break
            except OSError:
                if time.monotonic() >= deadline:
                    self.fail("Isolated SSH server did not start")
                time.sleep(0.05)
        peer = "peer-" + name
        return {"peer": peer, "user": self.user, "port": port, "ca": str(root / "ca"),
                "alias": "nd-" + peer.encode().hex() + "-windows-" + str(port),
                "host_key": (root / "host.pub").read_text().split(" ", 2)[0] + " " +
                            (root / "host.pub").read_text().split(" ", 2)[1]}

    def client(self, name, server):
        root = self.base / (name + " client with spaces")
        root.mkdir(mode=0o700)
        script = root / "adapter.py"
        source = SOURCE.read_text().replace('SSH = Path.home() / ".ssh"',
                                           "SSH = Path(" + repr(str(root / ".ssh")) + ")")
        source = source.replace('b"Include ~/.ssh/neardesk/contacts.conf\\n"',
                                repr(('Include "' + str(root / '.ssh/neardesk/contacts.conf') + '"\n').encode()))
        source = source.replace("f'  Include ~/.ssh/neardesk/{peer}.conf'",
                                "f'  Include \"" + str(root / '.ssh/neardesk') + "/{peer}.conf\"'")
        script.write_text(source)
        spec = importlib.util.spec_from_file_location("adapter_" + name, script)
        adapter = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(adapter)
        program = root / "NearDesk fake"
        program.write_text(FAKE)
        program.chmod(0o700)
        program.with_suffix(".json").write_text(json.dumps(server))
        adapter.main(["install", str(program)])
        return adapter, program

    def ssh(self, client, *command, check=True):
        adapter, _ = client
        state = self.nodes[1] if client is self.clients[0] else self.nodes[0]
        return run("ssh", "-F", adapter.SSH / "config", "nd-" + state["peer"], *command, check=check)

    def test_bidirectional_ssh_and_scp(self):
        for index, client in enumerate(self.clients):
            result = self.ssh(client, "printf paired")
            self.assertEqual(result.stdout, b"paired")
            adapter, _ = client
            state = self.nodes[1 - index]
            payload = self.base / f"source-{index}"
            destination = self.base / f"received-{index}"
            returned = self.base / f"returned-{index}"
            payload.write_bytes(bytes(range(256)) * 1024)
            run("scp", "-F", adapter.SSH / "config", payload, f'nd-{state["peer"]}:{destination}')
            run("scp", "-F", adapter.SSH / "config", f'nd-{state["peer"]}:{destination}', returned)
            self.assertEqual(returned.read_bytes(), payload.read_bytes())
            self.assertEqual((adapter.ROOT / "id_ed25519").stat().st_mode & 0o777, 0o600)

    def test_shortcut_and_personal_destinations(self):
        adapter, program = self.clients[0]
        config = adapter.SSH / "config"
        self.assertEqual(run("ssh", "-F", config, "pc9950", "printf short").stdout, b"short")
        personal = adapter.SSH / "custom.conf"
        personal.write_text("Host pc99*\n  HostName example.invalid\n  User existing\n")
        config.write_text(config.read_text() + f'Include "{personal}"\n')
        summary = run("ssh", "-G", "-F", config, "pc9950").stdout
        self.assertIn(b"hostname example.invalid", summary)
        self.assertNotIn(b"ssh-proxy", summary)
        self.assertEqual(self.ssh(self.clients[0], "printf stable").stdout, b"stable")
        self.assertNotEqual(run("ssh", "-F", config, "nd-unknown", "true", check=False).returncode, 0)

    def test_unrelated_destination_never_starts_neardesk(self):
        adapter, program = self.clients[0]
        config = adapter.SSH / "config"
        calls = program.with_suffix(".calls")
        config.write_text(config.read_text() + "Host localdev\n  HostName 127.0.0.1\n  Port 1\n")
        calls.unlink(missing_ok=True)
        run("ssh", "-F", config, "-o", "ConnectTimeout=2", "localdev", "true", check=False)
        self.assertFalse(calls.exists(), calls.read_text() if calls.exists() else "")

    def test_revoked_metadata_fails_closed_and_preserves_host_pin(self):
        client = self.clients[0]
        adapter, program = client
        self.ssh(client, "true")
        pin = adapter.ROOT / (self.nodes[1]["peer"] + ".hosts")
        before = pin.read_bytes()
        state = json.loads(program.with_suffix(".json").read_text())
        state["revoked"] = True
        program.with_suffix(".json").write_text(json.dumps(state))
        self.assertNotEqual(self.ssh(client, "true", check=False).returncode, 0)
        self.assertEqual(pin.read_bytes(), before)

    def test_other_authority_cannot_authenticate(self):
        self.ssh(self.clients[0], "true")
        self.ssh(self.clients[1], "true")
        adapter, _ = self.clients[1]
        server = self.nodes[1]
        rejected = run("ssh", "-F", "/dev/null", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=no",
                       "-o", "UserKnownHostsFile=/dev/null", "-o", "IdentitiesOnly=yes",
                       "-i", adapter.ROOT / "id_ed25519", "-o",
                       "CertificateFile=" + str(adapter.ROOT / (self.nodes[0]["peer"] + "-cert.pub")),
                       "-p", server["port"], self.user + "@127.0.0.1", "true", check=False)
        self.assertNotEqual(rejected.returncode, 0)

    def test_reinstall_preserves_key_and_existing_config(self):
        adapter, program = self.clients[0]
        config = adapter.SSH / "config"
        config.write_bytes(config.read_bytes() + b"Host example\n  User existing\n")
        identity = (adapter.ROOT / "id_ed25519").read_bytes()
        adapter.main(["install", str(program)])
        self.assertEqual((adapter.ROOT / "id_ed25519").read_bytes(), identity)
        self.assertEqual(config.read_bytes().count(adapter.INCLUDE), 1)
        self.assertIn(b"User existing", config.read_bytes())
        with self.assertRaises(ValueError):
            adapter.main(["prepare", "peer;exit"])


if __name__ == "__main__":
    unittest.main()
