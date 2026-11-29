import base64
import hashlib
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import uu_debug as uu


class DebugTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.root = Path(self.directory.name)
        self.config = {
            "schema_version": 1, "download_root": str(self.root / "downloads"),
            "hosts": {"pc9950": {"user": "admin", "port": 2222,
                "identity_file": "C:/SSH files/key", "known_hosts_file": "C:/SSH files/hosts",
                "host_key_alias": "verified-pc9950", "wsl_distribution": "Ubuntu-24.04"}},
        }
        self.debugger = uu.Debugger(self.config)

    def tearDown(self):
        self.directory.cleanup()

    def run_child(self, code, script="hostname", timeout=5):
        with patch.object(self.debugger, "ssh_command", return_value=[sys.executable, "-c", code]) as command:
            result = self.debugger.invoke("pc9950", script, timeout)
        self.assertEqual(command.call_count, 1)
        return result

    def test_long_unicode_script_uses_stdin_not_remote_command_line(self):
        script = "Write-Output '中文 $() ` \\\"'\n" * 2000
        result = self.run_child("import sys; sys.stdout.buffer.write(sys.stdin.buffer.read())", script)
        self.assertTrue(result["ok"])
        self.assertEqual(result["stdout"], uu.PRELUDE + script)
        args = self.debugger.ssh_command("pc9950")
        self.assertLess(len(" ".join(args)), 8191)
        self.assertNotIn(script, args)
        self.assertIn("StrictHostKeyChecking=yes", args)
        self.assertIn('UserKnownHostsFile="C:/SSH files/hosts"', args)
        self.assertIn("ConnectionAttempts=1", args)
        self.assertEqual(args[args.index("-F") + 1], "NUL" if str(args[0]).endswith(".exe") or sys.platform == "win32" else "/dev/null")

    def test_remote_nonzero_and_separate_stderr(self):
        result = self.run_child("import sys; print('out'); print('failure', file=sys.stderr); sys.exit(23)")
        self.assertFalse(result["ok"])
        self.assertEqual(result["exit_code"], 23)
        self.assertTrue(result["completion_known"])
        self.assertEqual(result["stdout"], "out\n")
        self.assertEqual(result["stderr"], "failure\n")

    def test_returned_output_is_bounded(self):
        result = self.run_child("import sys; sys.stdout.write('a' * 300000); sys.stderr.write('b' * 300000)")
        self.assertTrue(result["stdout_truncated"])
        self.assertTrue(result["stderr_truncated"])
        self.assertEqual(result["stdout_bytes"], 300000)
        self.assertEqual(len(result["stdout"]), uu.MAX_OUTPUT)

    def test_timeout_is_unknown_and_never_replayed(self):
        counter = self.root / "invocations"
        code = f"from pathlib import Path; import time; p=Path({str(counter)!r}); p.write_text(p.read_text()+'x' if p.exists() else 'x'); time.sleep(3)"
        result = self.run_child(code, timeout=1)
        self.assertEqual(result["state"], "completion_unknown")
        self.assertFalse(result["completion_known"])
        self.assertIsNone(result["exit_code"])
        self.assertEqual(counter.read_text(), "x")

    def test_authentication_rejection_is_not_retried(self):
        result = self.run_child("import sys; print('admin@127.0.0.1: Permission denied (publickey).', file=sys.stderr); sys.exit(255)")
        self.assertEqual(result["state"], "authentication_failed")

    def test_exit_255_without_ssh_diagnostic_is_unknown(self):
        result = self.run_child("import sys; sys.exit(255)")
        self.assertEqual(result["state"], "completion_unknown")

    def test_wsl_script_roundtrips_quotes_and_unicode(self):
        content = "printf '%s\\n' '中文' '$HOME' '`echo never`'\nexit 7\n"
        with patch.object(self.debugger, "invoke", return_value={"ok": True}) as invoke:
            self.debugger.execute("pc9950", content, shell="wsl", cwd="/tmp/a ' b")
        script = invoke.call_args.args[1]
        self.assertIn("'Ubuntu-24.04'", script)
        encoded = script.split("\n", 1)[1].split(" |", 1)[0].strip("'")
        decoded = base64.b64decode(encoded).decode()
        self.assertTrue(decoded.endswith(content))
        self.assertIn("cd -- '/tmp/a '\"'\"' b' || exit $?", decoded)

    def test_bad_configuration_cannot_inject_ssh_options(self):
        for field, value in (("port", True), ("address", "-oProxyCommand=evil"),
                             ("user", "admin\nother"), ("identity_file", "key%h"),
                             ("known_hosts_file", 'file\" -oStrictHostKeyChecking=no')):
            config = json.loads(json.dumps(self.config))
            config["hosts"]["pc9950"][field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                uu.Debugger(config)

    def download(self, actual, expected=None, destination="logs/file.bin"):
        expected = actual if expected is None else expected
        metadata = {"ok": True, "data": {"size": len(expected), "sha256": hashlib.sha256(expected).hexdigest()}}
        encoded_file = self.root / "payload.b64"
        encoded_file.write_bytes(base64.b64encode(actual))
        code = "import sys,base64; from pathlib import Path; sys.stdin.buffer.read(); sys.stdout.buffer.write(base64.b64decode(Path(" + repr(str(encoded_file)) + ").read_bytes()))"
        with patch.object(self.debugger, "json_script", return_value=metadata), patch.object(
                self.debugger, "ssh_command", return_value=[sys.executable, "-c", code]):
            return self.debugger.download_file("pc9950", "C:\\logs\\quote' 文件.bin", destination)

    def test_download_verifies_binary_and_never_overwrites(self):
        payload = bytes(range(256)) * 1024
        result = self.download(payload)
        self.assertTrue(result["ok"])
        self.assertEqual(Path(result["path"]).read_bytes(), payload)
        self.assertEqual(result["sha256"], hashlib.sha256(payload).hexdigest())
        with self.assertRaises(ValueError):
            self.download(b"replacement")
        self.assertEqual(Path(result["path"]).read_bytes(), payload)

    def test_download_hash_failure_leaves_no_destination_or_partial(self):
        result = self.download(b"changed", b"original")
        self.assertFalse(result["ok"])
        self.assertEqual(result["state"], "file_changed_or_corrupt")
        self.assertFalse((self.root / "downloads/logs/file.bin").exists())
        self.assertEqual(list((self.root / "downloads/logs").iterdir()), [])

    def test_download_rejects_escape_and_symlink(self):
        for destination in ("../escape", str(self.root / "absolute"), "."):
            with self.subTest(destination=destination), self.assertRaises(ValueError):
                self.download(b"x", destination=destination)
        (self.root / "downloads").mkdir()
        (self.root / "downloads/link").symlink_to(self.root, target_is_directory=True)
        with self.assertRaises(ValueError):
            self.download(b"x", destination="link/escape")

    def test_mcp_handshake_discovery_and_call(self):
        requests = [
            {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
            {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "uu_hosts", "arguments": {}}},
            {"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "uu_exec", "arguments": {"host": "pc9950", "script": "x", "unexpected": "y"}}},
            {"jsonrpc": "2.0", "id": 5, "method": "missing"},
        ]
        source = io.BytesIO("".join(json.dumps(r) + "\n" for r in requests).encode())
        destination = io.StringIO()
        uu.serve(self.debugger, source, destination)
        responses = [json.loads(line) for line in destination.getvalue().splitlines()]
        self.assertEqual([r["id"] for r in responses], [1, 2, 3, 4, 5])
        self.assertEqual(responses[0]["result"]["protocolVersion"], "2025-06-18")
        self.assertEqual(len(responses[1]["result"]["tools"]), 6)
        hosts = json.loads(responses[2]["result"]["content"][0]["text"])
        self.assertEqual(hosts["hosts"][0]["host"], "pc9950")
        self.assertEqual(hosts["connectivity"], "not_probed")
        self.assertTrue(responses[3]["result"]["isError"])
        self.assertEqual(responses[4]["error"]["code"], -32601)

    def test_real_cli_hosts_and_mcp_process(self):
        config = self.root / "hosts.json"
        config.write_text(json.dumps(self.config))
        program = [sys.executable, str(Path(uu.__file__)), "--config", str(config)]
        hosts = subprocess.run(program + ["hosts"], capture_output=True, check=True, timeout=5)
        self.assertTrue(json.loads(hosts.stdout)["ok"])
        request = {"jsonrpc": "2.0", "id": 1, "method": "tools/list"}
        mcp = subprocess.run(program + ["mcp"], input=json.dumps(request).encode() + b"\n", capture_output=True, check=True, timeout=5)
        self.assertEqual(len(json.loads(mcp.stdout)["result"]["tools"]), 6)
        self.assertEqual(mcp.stderr, b"")

    def test_mcp_bad_params_do_not_terminate_server(self):
        requests = b'not json\n{"jsonrpc":"2.0","id":1,"method":"initialize","params":[]}\n{"jsonrpc":"2.0","id":2,"method":"ping"}\n'
        output = io.StringIO()
        uu.serve(self.debugger, io.BytesIO(requests), output)
        responses = [json.loads(line) for line in output.getvalue().splitlines()]
        self.assertEqual(responses[0]["error"]["code"], -32700)
        self.assertEqual(responses[1]["error"]["code"], -32600)
        self.assertEqual(responses[2]["result"], {})


if __name__ == "__main__":
    unittest.main()
