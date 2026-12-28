"""Exercise Link against a temporary loopback relay without a phone."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

BIN = Path(__file__).resolve().parents[1] / "target" / "release" / (
    "joons-link.exe" if os.name == "nt" else "joons-link"
)


class Relay(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self):
        status, body, delay = self.server.replies.pop(0)
        self.send_response(status)
        if status == 307:
            self.send_header("Location", "/redirected")
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        time.sleep(delay)
        try:
            self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError):
            pass

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.calls.append(data["action"])
        self.reply()

    def do_GET(self):
        self.server.calls.append(self.path)
        self.reply()


class LinkContract(unittest.TestCase):
    def test_mcp_rejects_unsupported_selectors_before_dispatch_or_probe(self):
        cases = [
            ("link.status", {"devcie": "other"}),
            ("link.steps", {"deivce": "other", "params": {"date": "today"}}),
            ("link.devices", {"device": "other"}),
            ("link.diagnose", {"timeout_ms": 1000}),
            ("link.location", {"action": "other.action"}),
            ("link.ui", {"acton": "ui.status"}),
            ("link.call", {"action": "example.read", "device_id": "other"}),
            ("link.status", {"device": None}),
            ("link.steps", {"params": []}),
        ]
        with tempfile.TemporaryDirectory() as tmp:
            for probe in ["0", "1"]:
                env = dict(PATH=os.environ["PATH"], HOME=tmp, JOONS_CONTRACT_PROBE=probe,
                           JOONS_LINK_CONFIG=str(Path(tmp) / "absent.json"),
                           JOONS_LINK_ENDPOINT="http://127.0.0.1:1")
                if os.name == "nt":
                    env["SystemRoot"] = os.environ["SystemRoot"]
                with subprocess.Popen([BIN, "serve"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                      text=True, env=env) as proc:
                    guard = threading.Timer(10, proc.kill)
                    guard.start()
                    try:
                        def message(method, params, req_id=None):
                            msg = dict(jsonrpc="2.0", method=method, params=params)
                            if req_id is not None:
                                msg["id"] = req_id
                            print(json.dumps(msg), file=proc.stdin, flush=True)
                            if req_id is not None:
                                reply = json.loads(proc.stdout.readline())
                                self.assertEqual(reply["id"], req_id)
                                return reply

                        self.assertIn("result", message("initialize", dict(
                            protocolVersion="2025-06-18", clientInfo=dict(name="test", version="1"),
                            capabilities={}), 1))
                        message("notifications/initialized", {})
                        for i, (name, args) in enumerate(cases, 2):
                            with self.subTest(probe=probe, name=name, args=args):
                                reply = message("tools/call", dict(name=name, arguments=args), i)
                                self.assertEqual(reply.get("error", {}).get("code"), -32602)
                        if probe == "1":
                            ok = message("tools/call", dict(name="link.steps", arguments={
                                "device": "other", "params": {"nested": [1, 2]}}), 50)
                            self.assertTrue(ok["result"]["structuredContent"]["probe"])
                    finally:
                        proc.stdin.close()
                        proc.wait(timeout=5)
                        guard.cancel()

    def run_case(self, replies, calls, command="status"):
        with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(("127.0.0.1", 0), Relay) as server:
            config = Path(tmp) / "fixture.json"
            config.write_text(json.dumps({"devices": [{"device_id": "sample", "token": "fixture"}]}))
            server.calls = []
            server.replies = replies
            worker = threading.Thread(target=server.serve_forever, args=(0.02,), daemon=True)
            worker.start()
            env = dict(PATH=os.environ["PATH"], HOME=tmp, JOONS_LINK_CONFIG=str(config),
                       JOONS_LINK_ENDPOINT=f"http://127.0.0.1:{server.server_port}")
            if os.name == "nt":
                env["SystemRoot"] = os.environ["SystemRoot"]
            try:
                args = [BIN, command]
                if command == "status":
                    args += ["--timeout-ms", "1000"]
                start = time.monotonic()
                result = subprocess.check_output(args, env=env, timeout=5)
                duration = time.monotonic() - start
            finally:
                server.shutdown()
                worker.join()
            self.assertEqual(server.calls, calls)
            return json.loads(result), duration

    def test_http_status_precedes_decoding(self):
        for status, body, code in [(401, b"denied", "UNAUTHORIZED"),
                                   (403, b"", "UNAUTHORIZED"),
                                   (307, b"", "RELAY_ERROR"),
                                   (503, b'{"ok":true,"completed":true}', "RELAY_ERROR"),
                                   (200, b"invalid", "RELAY_ERROR")]:
            with self.subTest(status=status):
                out, _ = self.run_case([(status, body, 0)], ["battery.status"])
                self.assertEqual(out.get("code"), code)
                self.assertFalse(out["online"])

    def test_budget_covers_submit_and_poll_body(self):
        for poll in [False, True]:
            with self.subTest(poll=poll):
                replies = [(200, b'{"job_id":"sample"}', 0)] if poll else []
                calls = ["battery.status", "job_result"] if poll else ["battery.status"]
                replies.append((200, b'{"ok":true,"completed":true}', 2.5))
                out, duration = self.run_case(replies, calls)
                self.assertLess(duration, 2)
                self.assertFalse(out["ok"])
                self.assertIn("unknown", out["error"])

    def test_poll_rejection_preserves_auth_classification(self):
        out, _ = self.run_case([(200, b'{"job_id":"sample"}', 0), (403, b"denied", 0)],
                               ["battery.status", "job_result"])
        self.assertEqual(out["code"], "UNAUTHORIZED")

    def test_unknown_actions_share_one_error_shape(self):
        payloads = {
            "bt.bogus2333": {
                "ok": False, "completed": True, "code": "ACTION_NOT_SUPPORTED",
                "message": "알 수 없는 블루투스 동작입니다.",
            },
            "music.bogus2333": {
                "ok": False, "completed": True, "code": "AGENT_ROUTE_NOT_FOUND",
            },
            "ui.bogus2333": {
                "ok": False, "completed": True, "code": "UI_BAD_ACTION",
                "message": "unknown action: ui.bogus2333",
                "previous_package": "com.example.staleapp",
            },
        }
        expected_detail = {
            "bt.bogus2333": "알 수 없는 블루투스 동작입니다.",
            "music.bogus2333": "AGENT_ROUTE_NOT_FOUND",
            "ui.bogus2333": "unknown action: ui.bogus2333",
        }
        expected_original = {
            "bt.bogus2333": "ACTION_NOT_SUPPORTED",
            "music.bogus2333": "AGENT_ROUTE_NOT_FOUND",
            "ui.bogus2333": "UI_BAD_ACTION",
        }

        class ActionRelay(Relay):
            def do_POST(self):
                data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                self.server.calls.append(data["action"])
                body = json.dumps(payloads[data["action"]]).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(("127.0.0.1", 0), ActionRelay) as server:
            config = Path(tmp) / "fixture.json"
            config.write_text(json.dumps({"devices": [{"device_id": "sample", "token": "fixture"}]}))
            server.calls = []
            worker = threading.Thread(target=server.serve_forever, args=(0.02,), daemon=True)
            worker.start()
            env = dict(PATH=os.environ["PATH"], HOME=tmp, JOONS_LINK_CONFIG=str(config),
                       JOONS_LINK_ENDPOINT=f"http://127.0.0.1:{server.server_port}")
            if os.name == "nt":
                env["SystemRoot"] = os.environ["SystemRoot"]
            try:
                with subprocess.Popen([BIN, "serve"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                      text=True, env=env) as proc:
                    guard = threading.Timer(10, proc.kill)
                    guard.start()
                    try:
                        def message(method, params, req_id=None):
                            msg = dict(jsonrpc="2.0", method=method, params=params)
                            if req_id is not None:
                                msg["id"] = req_id
                            print(json.dumps(msg), file=proc.stdin, flush=True)
                            if req_id is not None:
                                reply = json.loads(proc.stdout.readline())
                                self.assertEqual(reply["id"], req_id)
                                return reply

                        self.assertIn("result", message("initialize", dict(
                            protocolVersion="2025-06-18", clientInfo=dict(name="test", version="1"),
                            capabilities={}), 1))
                        message("notifications/initialized", {})
                        shapes = []
                        for i, (tool, action) in enumerate(
                            [("link.bt", "bt.bogus2333"),
                             ("link.music", "music.bogus2333"),
                             ("link.ui", "ui.bogus2333")],
                            2,
                        ):
                            reply = message("tools/call", dict(name=tool, arguments={"action": action}), i)
                            result = reply["result"]
                            self.assertTrue(result["isError"])
                            body = result["structuredContent"]
                            self.assertEqual(body["ok"], False)
                            self.assertEqual(body["code"], "ACTION_NOT_SUPPORTED")
                            self.assertEqual(body["message"], f"Unknown or unsupported action '{action}'.")
                            self.assertEqual(body["detail"], expected_detail[action])
                            self.assertEqual(body["original_code"], expected_original[action])
                            self.assertEqual(body["action"], action)
                            self.assertNotIn("previous_package", body)
                            self.assertNotIn("com.example.staleapp", json.dumps(body))
                            shapes.append(sorted(k for k in body if k != "link"))
                        self.assertEqual(shapes[0], shapes[1])
                        self.assertEqual(shapes[1], shapes[2])
                    finally:
                        proc.stdin.close()
                        proc.wait(timeout=5)
                        guard.cancel()
            finally:
                server.shutdown()
                worker.join()

    def test_health_response_and_phone_completion_are_separate(self):
        out, _ = self.run_case([(503, b"busy", 0)], ["/healthz"], "diagnose")
        self.assertFalse(out["ok"])
        self.assertTrue(out["relay_health"]["reachable"])
        out, _ = self.run_case([(200, b'{"ok":true,"completed":true}', 0)], ["battery.status"])
        self.assertTrue(out["online"])


if __name__ == "__main__":
    unittest.main()
