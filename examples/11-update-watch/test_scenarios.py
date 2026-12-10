"""Offline fixture scenarios for the Update Watch ritual."""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import threading
import unittest


ROOT = Path(__file__).resolve().parent
BINARY = ROOT.parents[1] / "target/debug/summonr"
RITUAL = ROOT / "update-watch.yaml"
READ_COMMANDS = (
    "uw-pending-repo", "uw-pending-aur", "uw-last-upgrade", "uw-reboot-pending",
    "uw-gpu-busy", "uw-tool-versions", "uw-news",
)
MESA_TITLE = "Mesa manual intervention"
MESA_LINK = "https://archlinux.org/news/mesa-manual-intervention/"
MESA_QUOTE = "Before upgrading mesa, remove the conflicting test package."
DISPATCH = "hyprctl dispatch exec -- xdg-terminal-exec -e omarchy update\n"


@contextmanager
def local_server(routes, model_answer=None):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def reply(self, body, content_type):
            self.send_response(200)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            if self.path not in routes:
                self.send_error(404)
                return
            self.reply(*routes[self.path])

        def do_POST(self):
            if self.path != "/v1/chat/completions":
                self.send_error(404)
                return
            self.rfile.read(int(self.headers["Content-Length"]))
            if model_answer is None:
                self.send_error(503, "fixture model unavailable")
                return
            response = {
                "choices": [{
                    "message": {"content": json.dumps(model_answer)},
                    "finish_reason": "stop",
                }],
                "usage": {"prompt_tokens": 120, "completion_tokens": 64},
            }
            self.reply(json.dumps(response).encode("utf-8"), "application/json")

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        worker = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.02})
        worker.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}"
        finally:
            server.shutdown()
            worker.join()


def fixture_config(bindir, release_origin):
    fragment = (ROOT / "config.fragment.yaml").read_text(encoding="utf-8")
    if "UW_FIXTURES" in fragment:
        raise AssertionError("the installation fragment must omit UW_FIXTURES")
    fragment = fragment.replace("/home/OWNER/.local/share/update-watch/bin", str(bindir))
    # All command allowlists in the fragment are inline YAML lists. Inject
    # the sealed-down fixture environment only in this temporary config.
    fragment, patched = re.subn(
        r"(?m)^    env: \[([^\]]*)\]$",
        lambda match: "    env: [" + ", ".join(filter(None, (match[1], "UW_FIXTURES", "PATH"))) + "]",
        fragment,
    )
    if patched != len(READ_COMMANDS) + 3:  # digest, notification, terminal
        raise AssertionError("each command must have a fixture environment")
    return f"{fragment}\nopenai_url: {release_origin}\n"


class Scenario:
    def __init__(self, home, fixture, news_origin, release_origin):
        self.home = home
        self.fixture = fixture
        self.briefs = home / "briefs"
        self.briefs.mkdir()
        self.origins = {"get_text": news_origin, "get_json": release_origin}
        self.inputs = [
            "--arg", f"brief_root={self.briefs}",
            "--arg", f"news_origin={news_origin}", "--arg", f"news_url={news_origin}/news",
            "--arg", f"llama_origin={release_origin}", "--arg", f"llama_url={release_origin}/release",
        ]
        # Never inherit a model endpoint, credentials, desktop session or a
        # usable PATH. The configured fixture helpers have absolute shebangs.
        self.env = {
            "SUMMONR_HOME": str(home),
            "HOME": str(home),
            "UW_FIXTURES": str(fixture),
            "UW_LLAMA_ROOT": str(home / "llama"),
            "XDG_RUNTIME_DIR": str(home / "desktop"),
            "DBUS_SESSION_BUS_ADDRESS": "fixture-only",
            "WAYLAND_DISPLAY": "fixture-only",
            "PATH": str(home / "no-executables"),
        }

    def cli(self, *args, expected=0):
        result = subprocess.run(
            [BINARY, *args, "--json"], cwd=self.home, env=self.env,
            text=True, capture_output=True, timeout=20,
        )
        if result.returncode not in (expected if isinstance(expected, tuple) else (expected,)):
            raise AssertionError(
                f"{args}: expected exit {expected}, got {result.returncode}\n"
                f"{result.stdout}{result.stderr}"
            )
        envelope = json.loads(result.stdout)
        if not envelope["ok"]:
            raise AssertionError((args, envelope))
        return envelope["data"]

    def install_fixture_grants(self):
        self.cli("inscribe", RITUAL)
        for command in READ_COMMANDS:
            self.cli("allow", "update-watch", "--from", "cmd", "--select", "read", "--on", f"command={command}")
        # As install.sh grants them: the notification and the brief unheld, the update at the default floor.
        self.cli("allow", "update-watch", "--from", "cmd", "--select", "write", "--on", "command=notify", "--hold", "never")
        self.cli("allow", "update-watch", "--from", "cmd", "--select", "write", "--on", "command=run-update")
        for op, origin in self.origins.items():
            self.cli("allow", "update-watch", "--from", "http", "--select", op, "--on", f"origin={origin}")
        self.cli("allow", "update-watch", "--from", "file", "--select", "write_text", "--on", f"root={self.briefs}", "--hold", "never")

    def run(self):
        # 6 is `held`: the run ended with the update waiting for approval.
        record = self.cli("run", "update-watch", "--wait", *self.inputs, expected=(0, 6))
        result = record["result"]
        brief_path = Path(result["brief_path"])
        if brief_path != self.briefs / "brief-2026-12-11.md":
            raise AssertionError(brief_path)
        return record, brief_path.read_text(encoding="utf-8")

    def permit(self, petition, expected=0):
        result = self.cli("petition", "permit", petition, expected=expected)
        decision, = result["decided"]
        if (decision["id"], decision["operation"]) != (petition, "cmd.write"):
            raise AssertionError(decision)
        return decision


@contextmanager
def scenario(name, *, model_answer=None):
    with tempfile.TemporaryDirectory(prefix="uw-scenario-") as temp:
        home = Path(temp)
        fixture = shutil.copytree(ROOT / "fixtures" / name, home / "fixture")
        bin_path = shutil.copytree(ROOT / "bin", home / "bin")
        if model_answer is not None:
            # The kernel-news fixture normally exercises GPU-busy behavior.
            # An idle fixture copy lets the same news item exercise the judge.
            processes = fixture / "ps.out"
            processes.write_text(
                "".join(line for line in processes.read_text(encoding="utf-8").splitlines(keepends=True)
                        if not line.startswith("llama-server ")),
                encoding="utf-8",
            )
        news_routes = {"/news": ((fixture / "news.rss").read_bytes(), "application/rss+xml")}
        release_routes = {"/release": (b'{"tag_name":"b13004"}', "application/json")}
        with local_server(news_routes) as news_origin, local_server(release_routes, model_answer) as release_origin:
            config = home / "config"
            config.mkdir()
            (config / "config.yaml").write_text(fixture_config(bin_path, release_origin), encoding="utf-8")
            test = Scenario(home, fixture, news_origin, release_origin)
            try:
                test.install_fixture_grants()
                yield test
            finally:
                test.cli("core", "stop")


def kernel_news_report():
    script = {"posts": [{"title": MESA_TITLE, "manual_step": "before", "quote": MESA_QUOTE}]}
    with scenario("kernel-news", model_answer=script) as test:
        record, brief = test.run()
        if (test.fixture / "dispatched").exists():
            raise AssertionError("an unapproved update dispatched")
        return record, brief


class UpdateWatchScenarios(unittest.TestCase):
    def test_none_pending_writes_only_the_brief(self):
        with scenario("none") as test:
            record, brief = test.run()
            self.assertEqual(record["requests"], 0)
            self.assertIsNone(record["result"]["petition"])
            self.assertEqual(test.cli("petition"), [])
            self.assertFalse((test.fixture / "notified").exists())
            self.assertIn("Nothing pending.", brief)

    def test_routine_holds_one_update_and_notifies(self):
        with scenario("routine") as test:
            record, brief = test.run()
            result = record["result"]
            self.assertEqual(result["pending"], {"repo": 2, "aur": 1, "kernel": 0, "gpu": 0, "desktop": 0, "routine": 2})
            petition, = test.cli("petition")
            self.assertEqual(petition["id"], result["petition"])
            self.assertIn(result["petition"], (test.fixture / "notified").read_text(encoding="utf-8"))
            self.assertNotIn("Needs you", brief)
            self.assertFalse((test.fixture / "dispatched").exists())

    def test_kernel_news_renders_manual_instruction(self):
        record, brief = kernel_news_report()
        self.assertEqual(record["requests"], 1)
        result = record["result"]
        self.assertTrue(result["petition"])
        self.assertEqual(result["pending"]["kernel"], 1)
        self.assertGreaterEqual(result["pending"]["gpu"], 1)
        self.assertIn("Needs you: 1 Arch news step", brief)
        self.assertIn(f"{MESA_TITLE} (before updating): {MESA_QUOTE}", brief)
        self.assertIn("Reboot after", brief)
        self.assertIn("in use none running", brief)
        self.assertIn(result["petition"], brief)
        self.assertNotIn("Old Mesa note", brief)

    def test_gpu_busy_skips_judgment(self):
        with scenario("kernel-news") as test:
            record, brief = test.run()
            self.assertEqual(record["requests"], 0)
            self.assertTrue(record["result"]["petition"])
            self.assertIn("GPU busy", brief)
            self.assertIn("news not summarized", brief)
            self.assertIn(MESA_LINK, brief)

    def test_stale_petition_cannot_dispatch(self):
        with scenario("stale") as test:
            record, _ = test.run()
            old = record["result"]["petition"]
            packages = test.fixture / "checkupdates.out"
            with packages.open("a", encoding="utf-8") as output:
                output.write("ed 1.21-1 -> 1.22-1\n")
            decision = test.permit(old, expected=5)
            self.assertEqual(decision["status"], "stale")
            self.assertFalse((test.fixture / "dispatched").exists())
            refreshed, brief = test.run()
            current = refreshed["result"]["petition"]
            self.assertTrue(current)
            self.assertNotEqual(current, old)
            self.assertIn(current, brief)
            self.assertNotIn(old, brief)

    def test_model_down_keeps_links_and_petition(self):
        with scenario("model-down") as test:
            record, brief = test.run()
            self.assertEqual(record["requests"], 1)
            self.assertTrue(record["result"]["petition"])
            self.assertIn("news not summarized", brief)
            self.assertIn(MESA_TITLE, brief)
            self.assertIn(MESA_LINK, brief)

    def test_failed_repo_check_writes_brief_without_petition(self):
        with scenario("checkupdates-error") as test:
            record, brief = test.run()
            self.assertIn("Repo check failed", brief)
            self.assertIn("Pending repo updates: unknown.", brief)
            self.assertNotIn("Nothing pending.", brief)
            self.assertIsNone(record["result"]["petition"])
            self.assertEqual(test.cli("petition"), [])
            self.assertFalse((test.fixture / "notified").exists())

    def test_permit_records_fixture_dispatch(self):
        with scenario("routine") as test:
            record, _ = test.run()
            decision = test.permit(record["result"]["petition"])
            self.assertEqual(decision["status"], "applied")
            self.assertEqual((test.fixture / "dispatched").read_text(encoding="utf-8"), DISPATCH)

    def test_permit_without_hyprland_fails_without_dispatch(self):
        with scenario("routine") as test:
            record, _ = test.run()
            (test.fixture / "no-hyprland").touch()
            decision = test.permit(record["result"]["petition"], expected=11)
            self.assertEqual(decision["status"], "failed")
            self.assertIn("no Hyprland session", decision["result"]["error"])
            self.assertFalse((test.fixture / "dispatched").exists())


if __name__ == "__main__":
    unittest.main()
