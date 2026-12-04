"""Exercise the real MCP supervisor with a disposable local JSON-RPC server."""
import json
import os
from pathlib import Path
import queue
import subprocess
import sys
import tempfile
import threading
import time
import unittest


FIXTURE = r'''
import json, os, sys, time
from pathlib import Path
path = Path(sys.argv[1])
mode = sys.argv[2]
state = json.loads(path.read_text()) if path.exists() else {"starts": 0, "actions": 0, "initializes": 0}
state["starts"] += 1
def save():
    path.write_text(json.dumps(state))
def reply(message, result):
    print(json.dumps({"jsonrpc":"2.0", "id":message["id"], "result":result}), flush=True)
save()
ready = False
subscriptions = []
for line in sys.stdin:
    message = json.loads(line)
    method = message.get("method")
    if method == "initialize":
        state["initializes"] += 1
        save()
        if mode == "slow" and state["starts"] > 1: time.sleep(.4)
        version = "2025-06-18" if mode == "changed" and state["starts"] > 1 else "2024-11-05"
        reply(message, {"protocolVersion":version, "capabilities":{"resources":{"subscribe":True},"tools":{}}, "serverInfo":{"name":"fixture","version":"1"}})
    elif method == "notifications/initialized": ready = True
    elif method == "resources/subscribe":
        subscriptions.append(message["params"]["uri"])
        reply(message, {})
    elif method == "resources/unsubscribe":
        subscriptions.remove(message["params"]["uri"])
        reply(message, {})
    elif method == "tools/call":
        name = message["params"]["name"]
        if name in ("mutate", "mutate_and_exit"):
            state["actions"] += 1
            save()
        if name == "mutate_and_exit": os._exit(7)
        if name == "invalid_output":
            print("this is not JSON", flush=True)
            os._exit(8)
        if name == "stderr": print("fixture diagnostic", file=sys.stderr, flush=True)
        reply(message, {**state, "ready":ready, "subscriptions":subscriptions, "pid":os.getpid()})
        if name == "exit_after_reply": os._exit(0)
    elif method == "server/discover": reply(message, {"supportedVersions":["2026-07-28"],"capabilities":{"tools":{}}})
'''


class Client:
    def __init__(self, root, mode="normal", missing=False):
        self.root = root
        script = root / "server.py"
        script.write_text(FIXTURE)
        binary = os.environ.get("NEARDESK_MCP_TEST_BINARY")
        if not binary:
            raise RuntimeError("Set NEARDESK_MCP_TEST_BINARY to the built neardesk-mcp-host executable")
        self.stderr = (root / "stderr.log").open("wb")
        program = str(root / "missing-server.exe") if missing else sys.executable
        self.process = subprocess.Popen([binary, program, str(script), str(root / "state.json"), mode],
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.stderr,
                                        creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0)
        self.lines = queue.Queue()
        def read():
            for line in self.process.stdout:
                self.lines.put(json.loads(line))
            self.lines.put(None)
        self.reader = threading.Thread(target=read, daemon=True)
        self.reader.start()
        self.sequence = 0

    def send(self, method, params=None, request=True):
        value = {"jsonrpc":"2.0", "method":method}
        if params is not None: value["params"] = params
        if request:
            self.sequence += 1
            value["id"] = self.sequence
        self.process.stdin.write((json.dumps(value) + "\n").encode())
        self.process.stdin.flush()
        return value.get("id")

    def receive(self):
        value = self.lines.get(timeout=8)
        if value is None: raise AssertionError("Supervisor closed its stdio session")
        return value

    def call(self, name):
        request = self.send("tools/call", {"name":name,"arguments":{}})
        response = self.receive()
        if response["id"] != request: raise AssertionError(response)
        return response

    def initialize(self):
        self.send("initialize", {"protocolVersion":"2024-11-05", "capabilities":{}, "clientInfo":{"name":"test","version":"1"}})
        response = self.receive()
        if "error" in response:
            raise AssertionError((response, (self.root / "stderr.log").read_text(errors="replace")))
        self.send("notifications/initialized", request=False)

    def close(self):
        self.process.stdin.close()
        try: self.process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(timeout=5)
            raise AssertionError("Supervisor did not close after client EOF")
        finally:
            self.reader.join(timeout=2)
            self.process.stdout.close()
            self.stderr.close()


class SupervisorTests(unittest.TestCase):
    def setUp(self):
        # Windows build executables may run at low integrity; keep their fixture writes there.
        low = Path(os.environ.get("LOCALAPPDATA", "")).parent / "LocalLow"
        parent = low if os.name == "nt" and low.is_dir() else None
        self.directory = tempfile.TemporaryDirectory(prefix="neardesk-mcp-test-", dir=parent)
        self.addCleanup(self.directory.cleanup)

    def client(self, **args):
        client = Client(Path(self.directory.name), **args)
        self.addCleanup(client.close)
        return client

    def test_idle_exit_recovers_the_legacy_handshake(self):
        c = self.client(); c.initialize()
        self.assertTrue(c.call("exit_after_reply")["result"]["ready"])
        time.sleep(.2)
        result = c.call("echo")["result"]
        self.assertEqual(result["starts"], 2)
        self.assertEqual(result["initializes"], 2)
        self.assertTrue(result["ready"])

    def test_lost_mutation_reply_is_unknown_and_never_replayed(self):
        c = self.client(); c.initialize()
        error = c.call("mutate_and_exit")["error"]["data"]
        self.assertEqual(error["state"], "completion_unknown")
        self.assertFalse(error["automatic_action_retry"])
        result = c.call("echo")["result"]
        self.assertEqual(result["starts"], 2)
        self.assertEqual(result["actions"], 1)

    def test_read_subscription_is_restored(self):
        c = self.client(); c.initialize()
        c.send("resources/subscribe", {"uri":"neardesk://inbox/fixture"}); c.receive()
        c.call("exit_after_reply"); time.sleep(.2)
        self.assertEqual(c.call("echo")["result"]["subscriptions"], ["neardesk://inbox/fixture"])

    def test_cancel_during_recovery_never_dispatches_queued_action(self):
        c = self.client(mode="slow"); c.initialize()
        c.call("exit_after_reply"); time.sleep(.2)
        action = c.send("tools/call", {"name":"mutate","arguments":{}})
        c.send("notifications/cancelled", {"requestId":action}, request=False)
        result = c.call("echo")["result"]
        self.assertEqual(result["actions"], 0)
        self.assertEqual(result["starts"], 2)

    def test_protocol_change_rejects_queued_action_before_execution(self):
        c = self.client(mode="changed"); c.initialize()
        c.call("exit_after_reply"); time.sleep(.2)
        error = c.call("mutate")["error"]
        self.assertEqual(error["data"]["state"], "not_executed")
        self.assertIn("protocol", error["message"])
        c.initialize()
        self.assertEqual(c.call("echo")["result"]["actions"], 0)

    def test_invalid_child_output_recovers_without_leaking_non_json(self):
        c = self.client(); c.initialize()
        self.assertEqual(c.call("invalid_output")["error"]["data"]["state"], "completion_unknown")
        self.assertEqual(c.call("echo")["result"]["starts"], 2)

    def test_stateless_requests_and_stderr_pass_through(self):
        c = self.client()
        c.send("server/discover"); self.assertIn("supportedVersions", c.receive()["result"])
        self.assertEqual(c.call("stderr")["result"]["starts"], 1)
        self.assertEqual(c.call("echo")["result"]["initializes"], 0)

    def test_missing_server_does_not_close_client_transport(self):
        c = self.client(missing=True)
        for _ in range(2):
            self.assertEqual(c.call("echo")["error"]["data"]["state"], "not_executed")
            self.assertIsNone(c.process.poll())


if __name__ == "__main__":
    unittest.main()
