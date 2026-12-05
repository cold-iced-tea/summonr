import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parent


class Helpers(unittest.TestCase):
    def fixture(self, name):
        return ROOT / "fixtures" / name

    def copy_fixture(self, name):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        return shutil.copytree(self.fixture(name), Path(temp.name) / name)

    def run_helper(self, name, fixture, *args):
        # Fixture tests also isolate PATH. Accidentally reaching a live command
        # would fail to resolve it even if fixture handling regressed.
        return subprocess.run(
            [sys.executable, "-B", str(ROOT / "bin" / f"uw-{name}"), *args],
            env={"UW_FIXTURES": str(fixture), "PATH": ""},
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=5,
        )

    def output(self, name, fixture, *args):
        run = self.run_helper(name, fixture, *args)
        self.assertEqual(run.returncode, 0, run.stderr)
        return run.stdout

    def result(self, name, fixture, *args):
        return json.loads(self.output(name, fixture, *args))

    def test_none_pending_exit2_is_empty(self):
        fixture = self.fixture("none")
        for helper in ("pending-repo", "pending-aur"):
            self.assertEqual(self.result(helper, fixture), {"ok": True, "packages": [], "error": None})

    def test_checkupdates_error_is_not_empty(self):
        fixture = self.fixture("checkupdates-error")
        report = self.result("pending-repo", fixture)
        self.assertFalse(report["ok"])
        self.assertEqual(report["packages"], [])
        self.assertIn("Cannot fetch updates", report["error"])
        digest = self.run_helper("pending-digest", fixture)
        self.assertNotEqual(digest.returncode, 0)
        self.assertEqual(digest.stdout, "")

    def test_routine_list(self):
        fixture = self.fixture("routine")
        self.assertEqual(self.result("pending-repo", fixture), {
            "ok": True,
            "packages": [
                {"name": "ripgrep", "from": "15.1.0-1", "to": "15.1.0-2"},
                {"name": "jq", "from": "1.8.1-1", "to": "1.8.1-2"},
            ],
            "error": None,
        })
        self.assertEqual(self.result("pending-aur", fixture)["packages"], [
            {"name": "example-bin", "from": "1.1-1", "to": "1.2-1"},
        ])

    def test_last_upgrade_parse(self):
        fixture = self.copy_fixture("kernel-news")
        self.assertEqual(self.result("last-upgrade", fixture), {
            "at": "2026-11-11T10:20:01-07:00", "changed": 2,
        })
        log = fixture / "pacman.log"
        with log.open("a", encoding="utf-8") as out:
            out.write(
                "[2026-11-20T10:00:00+0000] [PACMAN] starting full system upgrade\n"
                "[2026-11-20T10:00:01+0000] [ALPM] transaction started\n"
                "[2026-11-20T10:00:02+0000] [ALPM] upgraded jq (1.8.1-1 -> 1.8.1-2)\n"
                "[2026-11-20T10:00:03+0000] [ALPM] transaction completed\n"
            )
        self.assertEqual(self.result("last-upgrade", fixture), {
            "at": "2026-11-20T10:00:00+00:00", "changed": 1,
        })
        self.assertEqual(self.result("last-upgrade", fixture, "--brief")["checked_on"], "2026-12-11")

    def test_reboot_pending(self):
        self.assertEqual(self.result("reboot-pending", self.fixture("kernel-news")), {
            "running": "7.1.9-arch1-1", "package": None, "installed": None, "pending": True,
        })
        self.assertFalse(self.result("reboot-pending", self.fixture("none"))["pending"])

    def test_booted_omarchy_kernel_with_two_kernels_installed(self):
        self.assertEqual(self.result("reboot-pending", self.fixture("two-kernels")), {
            "running": "7.3.6-11-omarchy",
            "package": "linux-omarchy",
            "installed": "1:7.3.6-11",
            "pending": False,
        })

    def test_unowned_kernel_with_modules_does_not_need_reboot(self):
        fixture = self.copy_fixture("two-kernels")
        (fixture / "pacman.out").write_text("", encoding="utf-8")
        (fixture / "pacman.exit").write_text("1\n", encoding="utf-8")
        self.assertEqual(self.result("reboot-pending", fixture), {
            "running": "7.3.6-11-omarchy", "package": None, "installed": None, "pending": False,
        })

    def test_gpu_busy(self):
        self.assertEqual(self.result("gpu-busy", self.fixture("kernel-news")), {
            "busy": True, "why": ["llama-server"],
        })
        self.assertEqual(self.result("gpu-busy", self.fixture("model-down")), {
            "busy": False, "why": [],
        })
        fixture = self.copy_fixture("model-down")
        (fixture / "ps.out").write_text(
            "python3 /usr/bin/python3 /tmp/lab/benchmark_runner.py\n"
            "editor editor /tmp/llama-server\n",
            encoding="utf-8",
        )
        self.assertEqual(self.result("gpu-busy", fixture), {
            "busy": True, "why": ["benchmark_runner.py"],
        })

    def test_tool_versions_prefers_latest_build_number(self):
        version = self.result("tool-versions", self.fixture("routine"))["llama_cpp"]
        self.assertEqual(version["installed_latest"], "b12336")
        self.assertIsNone(version["in_use"])
        self.assertEqual(version["in_use_text"], "none running")
        self.assertEqual(Path(version["path"]).name, "llama-b12336")

    def test_tool_versions_reports_running_build_separately(self):
        fixture = self.copy_fixture("kernel-news")
        version = self.result("tool-versions", fixture)["llama_cpp"]
        self.assertEqual(version["installed_latest"], "b12336")
        self.assertEqual(version["in_use"], "b12335")
        self.assertEqual(version["in_use_text"], "b12335")
        with (fixture / "ps.out").open("a", encoding="utf-8") as out:
            out.write("llama-server /opt/llama/llama-b9999/llama-server\n")
        version = self.result("tool-versions", fixture)["llama_cpp"]
        self.assertIsNone(version["in_use"])
        self.assertEqual(version["in_use_builds"], ["b9999", "b12335"])
        self.assertEqual(version["in_use_text"], "b9999, b12335")

    def test_news_newer_than_upgrade_only(self):
        fixture = self.fixture("kernel-news")
        posts = self.result("news", fixture, "2026-11-11T10:20:01-07:00")
        self.assertEqual(posts, [{
            "title": "Mesa manual intervention",
            "link": "https://archlinux.org/news/mesa-manual-intervention/",
            "date": "2026-11-18T19:00:00+00:00",
            "text": "Before upgrading mesa, remove the conflicting test package.",
        }])
        self.assertEqual(self.result("news", fixture, "2026-11-18T12:00:00-07:00"), [])

    def test_news_malformed(self):
        fixture = self.copy_fixture("kernel-news")
        for malformed in ("<rss><channel>", "<html>Unavailable</html>"):
            (fixture / "news.rss").write_text(malformed, encoding="utf-8")
            self.assertFalse(self.result("news", fixture, "2026-11-11T00:00:00Z")["ok"])

    def test_news_matches_only_whole_installed_package_names(self):
        fixture = self.copy_fixture("kernel-news")
        matched = self.result("news", fixture, "2026-11-11T00:00:00Z", "--match-installed")
        self.assertEqual(matched[0]["packages"], ["mesa"])
        (fixture / "installed.out").write_text("mes\n", encoding="utf-8")
        self.assertEqual(self.result("news", fixture, "2026-11-11T00:00:00Z", "--match-installed"), [])

    def test_digest_order_independent(self):
        fixture = self.copy_fixture("routine")
        original = self.output("pending-digest", fixture)
        lines = []
        for command in ("checkupdates", "yay"):
            path = fixture / f"{command}.out"
            pending = path.read_text(encoding="utf-8").splitlines(keepends=True)
            lines.extend(pending)
            path.write_text("".join(reversed(pending)), encoding="utf-8")
        self.assertEqual(original, hashlib.sha256("".join(sorted(lines)).encode()).hexdigest() + "\n")
        self.assertEqual(self.output("pending-digest", fixture), original)

    def test_digest_changes_with_list(self):
        self.assertNotEqual(self.output("pending-digest", self.fixture("routine")),
                            self.output("pending-digest", self.fixture("stale")))

    def test_digest_rejects_a_list_that_differs_from_the_report(self):
        fixture = self.fixture("routine")
        repo = self.result("pending-repo", fixture, "--snapshot")
        aur = self.result("pending-aur", fixture, "--snapshot")
        digests = (repo["digest"], aur["digest"])
        self.assertEqual(self.output("pending-digest", fixture, *digests),
                         self.output("pending-digest", fixture))
        changed = self.run_helper("pending-digest", self.fixture("stale"), *digests)
        self.assertEqual(changed.returncode, 1)
        self.assertIn("changed since the brief", changed.stderr)

    def test_open_terminal_no_session(self):
        fixture = self.copy_fixture("routine")
        (fixture / "no-hyprland").touch()
        result = self.run_helper("open-terminal", fixture)
        self.assertEqual(result.returncode, 1)
        self.assertIn("no Hyprland session", result.stderr)
        self.assertFalse((fixture / "dispatched").exists())

    def test_open_terminal_records_fixed_dispatch(self):
        fixture = self.copy_fixture("routine")
        self.output("open-terminal", fixture)
        self.assertEqual((fixture / "dispatched").read_text(),
                         "hyprctl dispatch exec -- xdg-terminal-exec -e omarchy update\n")

    def test_notify_records_headline_in_fixture_mode(self):
        fixture = self.copy_fixture("routine")
        headline = "Updates available (kernel & desktop)"
        self.output("notify", fixture, headline)
        self.assertEqual((fixture / "notified").read_text(encoding="utf-8"), headline + "\n")

    def test_odd_package_names(self):
        fixture = self.copy_fixture("routine")
        (fixture / "checkupdates.out").write_text(
            "-rf 1-1 -> 2-1\nname with spaces 2-1 -> 3-1\n", encoding="utf-8"
        )
        self.assertEqual([p["name"] for p in self.result("pending-repo", fixture)["packages"]],
                         ["-rf", "name with spaces"])


if __name__ == "__main__":
    unittest.main()
