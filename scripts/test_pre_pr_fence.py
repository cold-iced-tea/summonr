#!/usr/bin/env python3
"""Deterministic tests for the fail-closed pre-PR fence (Threats 1, 2, 3, 4, 5, 7).

Each test fails without the corresponding fix in `.scry-wards.toml`,
`.leyline-cycle-baseline.json`, `scripts/arch-check.sh`,
`scripts/check_crate_boundaries.py`, or `.github/workflows/ci.yml`.
"""
import json
import os
import pathlib
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
ROOT = pathlib.Path(__file__).resolve().parents[1]
ARCH_CHECK = ROOT / "scripts/arch-check.sh"
WARDS_FILE = ROOT / ".scry-wards.toml"
BASELINE_FILE = ROOT / ".leyline-cycle-baseline.json"
CI_FILE = ROOT / ".github/workflows/ci.yml"

sys.path.insert(0, str(ROOT / "scripts"))
import check_crate_boundaries  # noqa: E402


def write_executable(path: pathlib.Path, content: str) -> pathlib.Path:
    path.write_text(content, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return path


def make_minimal_repo(tmp: pathlib.Path) -> pathlib.Path:
    """Create a minimal valid git repo matching Summonr's ward structure."""
    repo = tmp / "repo"
    (repo / "crates/summonr-authority/src").mkdir(parents=True)
    (repo / "crates/summonr-proto/src").mkdir(parents=True)
    (repo / "crates/summonr-ritual/src").mkdir(parents=True)
    (repo / "crates/summonr-core/src").mkdir(parents=True)
    (repo / "crates/summonr-test-support/src").mkdir(parents=True)
    (repo / "src").mkdir(parents=True)
    (repo / "scripts").mkdir(parents=True)
    (repo / "crates/summonr-authority/tests").mkdir(parents=True)

    shutil.copy2(WARDS_FILE, repo / ".scry-wards.toml")
    shutil.copy2(ARCH_CHECK, repo / "scripts/arch-check.sh")
    shutil.copy2(ROOT / "scripts/check_crate_boundaries.py", repo / "scripts/check_crate_boundaries.py")

    (repo / "Cargo.toml").write_text(
        '[workspace]\nmembers = [".", "crates/*"]\n\n[package]\nname = "summonr"\nversion = "0.1.0"\n',
        encoding="utf-8",
    )
    (repo / "crates/summonr-proto/Cargo.toml").write_text(
        '[package]\nname = "summonr-proto"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    (repo / "crates/summonr-ritual/Cargo.toml").write_text(
        '[package]\nname = "summonr-ritual"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    (repo / "crates/summonr-test-support/Cargo.toml").write_text(
        '[package]\nname = "summonr-test-support"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    (repo / "crates/summonr-authority/Cargo.toml").write_text(
        '[package]\nname = "summonr-authority"\nversion = "0.1.0"\n\n'
        '[dependencies]\nsummonr-proto = { path = "../summonr-proto" }\n'
        'summonr-ritual = { path = "../summonr-ritual" }\n',
        encoding="utf-8",
    )
    (repo / "crates/summonr-core/Cargo.toml").write_text(
        '[package]\nname = "summonr-core"\nversion = "0.1.0"\n\n'
        '[dev-dependencies]\nsummonr-test-support = { path = "../summonr-test-support" }\n',
        encoding="utf-8",
    )
    (repo / "crates/summonr-core/src/lib.rs").write_text(
        "pub(crate) use summonr_proto::schema;\n", encoding="utf-8"
    )
    for mod in ("keys", "ritual", "util"):
        (repo / f"crates/summonr-core/src/{mod}.rs").write_text(
            f"pub(crate) use summonr_proto::{mod};\n", encoding="utf-8"
        )
    (repo / "src/main.rs").write_text(
        "pub(crate) use summonr_ritual::ritual;\nmod cli;\nfn main() {}\n",
        encoding="utf-8",
    )
    (repo / "crates/summonr-authority/tests/tier1_authority_oracles.rs").write_text(
        "// oracle placeholder\n", encoding="utf-8"
    )

    subprocess.run(["git", "-C", str(repo), "init", "-q"], check=True)
    subprocess.run(["git", "-C", str(repo), "config", "user.name", "Test"], check=True)
    subprocess.run(["git", "-C", str(repo), "config", "user.email", "test@example.invalid"], check=True)
    subprocess.run(["git", "-C", str(repo), "add", "."], check=True)
    subprocess.run(["git", "-C", str(repo), "commit", "-q", "-m", "init"], check=True)
    return repo


def make_stubs(
    tmp: pathlib.Path,
    *,
    scry_exit=0,
    scry_json=None,
    scry_raw=None,
    leyline_exit=0,
    leyline_json=None,
    leyline_raw=None,
    claim_exit=0,
):
    log_file = tmp / "invocations.log"
    if scry_raw is not None:
        scry_payload = scry_raw
    else:
        scry_payload = json.dumps(
            scry_json
            if scry_json is not None
            else {
                "format": "scry-check-diff/1",
                "ok": True,
                "hard_gates": {
                    "crate_cycles": [],
                    "non_dev_test_support_leaks": [],
                    "ward_violations": [],
                },
                "omens": [
                    {
                        "score": 14,
                        "file": "CHANGELOG.md",
                        "drivers": [{"touched": "src/main.rs", "co_commits": 14}],
                    }
                ],
            }
        )
    if leyline_raw is not None:
        leyline_payload = leyline_raw
    else:
        leyline_payload = json.dumps(
            leyline_json
            if leyline_json is not None
            else {
                "_meta": {"quarantined_symbols": []},
                "ok": True,
                "cycles": [],
                "errors": [],
                "status": "ok",
            }
        )
    scry_payload_file = tmp / "scry_payload.txt"
    leyline_payload_file = tmp / "leyline_payload.txt"
    scry_payload_file.write_text(scry_payload, encoding="utf-8")
    leyline_payload_file.write_text(leyline_payload, encoding="utf-8")

    scry_bin = write_executable(
        tmp / "stub-scry",
        f"""#!/usr/bin/env bash
printf 'scry:%s\\n' "$*" >> {json.dumps(str(log_file))}
cat {json.dumps(str(scry_payload_file))}
exit {scry_exit}
""",
    )
    leyline_bin = write_executable(
        tmp / "stub-leyline",
        f"""#!/usr/bin/env bash
printf 'leyline:%s\\n' "$*" >> {json.dumps(str(log_file))}
if [[ "$*" == *"claim-check"* ]]; then
  printf '{{"status":"stale"}}\\n'
  exit {claim_exit}
fi
if [[ "$*" == *"graph-check"* ]]; then
  cat {json.dumps(str(leyline_payload_file))}
  exit {leyline_exit}
fi
exit 0
""",
    )
    return scry_bin, leyline_bin, log_file


class PrePrFenceTests(unittest.TestCase):
    def test_threat1_working_tree_flag_and_uncommitted_diff(self):
        """Threat 1: arch-check.sh passes --working-tree to scry dom check-diff
        and fails on uncommitted working-tree manifest violations."""
        with tempfile.TemporaryDirectory(prefix="summonr-fence-test-") as td:
            tmp = pathlib.Path(td)
            repo = make_minimal_repo(tmp)
            scry_bin, leyline_bin, log_file = make_stubs(tmp)

            env = dict(os.environ, SCRY_BIN=str(scry_bin), LEYLINE_BIN=str(leyline_bin))
            proc = subprocess.run(
                [str(ARCH_CHECK), "--repo", str(repo), "--json"],
                env=env,
                text=True,
                capture_output=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            logged = log_file.read_text(encoding="utf-8")
            self.assertIn("--working-tree", logged)
            self.assertIn("--wards", logged)
            self.assertIn("--commits 300", logged)
            self.assertIn("--min-weight 8", logged)

            # Introduce an uncommitted working-tree violation (HEAD remains clean).
            (repo / "crates/summonr-core/Cargo.toml").write_text(
                '[package]\nname = "summonr-core"\nversion = "0.1.0"\n\n'
                '[build-dependencies]\nsummonr-test-support = { path = "../summonr-test-support" }\n',
                encoding="utf-8",
            )
            failed = subprocess.run(
                [str(ARCH_CHECK), "--repo", str(repo), "--json"],
                env=env,
                text=True,
                capture_output=True,
            )
            self.assertNotEqual(failed.returncode, 0, "uncommitted working-tree leak must fail")

    def test_threat2_fail_closed_missing_binary_and_nonzero_exit(self):
        """Threat 2: exit 2 when scry or leyline is missing; never swallow non-zero exits."""
        with tempfile.TemporaryDirectory(prefix="summonr-fence-test-") as td:
            tmp = pathlib.Path(td)
            repo = make_minimal_repo(tmp)
            scry_bin, leyline_bin, _ = make_stubs(tmp)

            # Missing scry (clean PATH without scry) -> exit 2.
            clean_env = {"PATH": "/usr/bin:/bin", "HOME": os.environ.get("HOME", "/tmp")}
            res = subprocess.run(
                [str(ARCH_CHECK), "--repo", str(repo)],
                env=clean_env,
                text=True,
                capture_output=True,
            )
            self.assertEqual(res.returncode, 2, res.stderr)

            # scry present, leyline missing -> exit 2.
            res = subprocess.run(
                [str(ARCH_CHECK), "--repo", str(repo)],
                env=dict(clean_env, SCRY_BIN=str(scry_bin)),
                text=True,
                capture_output=True,
            )
            self.assertEqual(res.returncode, 2, res.stderr)

            # scry exits 1 -> must NOT be swallowed.
            scry_fail, leyline_ok, _ = make_stubs(tmp, scry_exit=1)
            res = subprocess.run(
                [str(ARCH_CHECK), "--repo", str(repo)],
                env=dict(os.environ, SCRY_BIN=str(scry_fail), LEYLINE_BIN=str(leyline_ok)),
                text=True,
                capture_output=True,
            )
            self.assertNotEqual(res.returncode, 0)

            # scry exits 0 but nested hard_gates / ok=false -> must fail closed.
            scry_bad_json, leyline_ok, _ = make_stubs(
                tmp,
                scry_exit=0,
                scry_json={
                    "format": "scry-check-diff/1",
                    "ok": False,
                    "hard_gates": {
                        "crate_cycles": [["a", "b", "a"]],
                        "non_dev_test_support_leaks": [],
                        "ward_violations": [],
                    },
                },
            )
            res = subprocess.run(
                [str(ARCH_CHECK), "--repo", str(repo)],
                env=dict(os.environ, SCRY_BIN=str(scry_bad_json), LEYLINE_BIN=str(leyline_ok)),
                text=True,
                capture_output=True,
            )
            self.assertNotEqual(res.returncode, 0)

            # Anchored claims with stale claim-check (exit 5) -> fails closed with exit 5.
            scry_ok, leyline_stale, _ = make_stubs(tmp, claim_exit=5)
            claims_file = repo / ".leyline-claims.json"
            claims_file.write_text('[{"claim_id": "c1"}]', encoding="utf-8")
            res = subprocess.run(
                [str(ARCH_CHECK), "--repo", str(repo)],
                env=dict(os.environ, SCRY_BIN=str(scry_ok), LEYLINE_BIN=str(leyline_stale)),
                text=True,
                capture_output=True,
            )
            self.assertEqual(res.returncode, 5, res.stderr)

        # Static hygiene: no `|| true` in arch-check.sh or ci.yml.
        self.assertNotIn("|| true", ARCH_CHECK.read_text(encoding="utf-8"))
        self.assertNotIn("|| true", CI_FILE.read_text(encoding="utf-8"))

    def test_strict_json_validation_and_quarantined_symbols(self):
        """Strict JSON checks fail closed on empty/invalid JSON, missing ok, ok:false on exit 0,
        and non-empty _meta.quarantined_symbols."""
        with tempfile.TemporaryDirectory(prefix="summonr-fence-test-") as td:
            tmp = pathlib.Path(td)
            repo = make_minimal_repo(tmp)

            cases = [
                ("empty leyline JSON", dict(leyline_raw="")),
                ("invalid leyline JSON", dict(leyline_raw="{not-json")),
                ("non-dict leyline JSON", dict(leyline_raw="[]")),
                ("missing ok in leyline", dict(leyline_json={"cycles": []})),
                ("missing ok in scry", dict(scry_json={"hard_gates": {}})),
                (
                    "leyline exit 0 with ok=false",
                    dict(leyline_exit=0, leyline_json={"ok": False, "cycles": []}),
                ),
                (
                    "non-empty _meta.quarantined_symbols",
                    dict(
                        leyline_exit=0,
                        leyline_json={
                            "_meta": {"quarantined_symbols": ["crates/foo/src/lib.rs::bad"]},
                            "ok": True,
                            "cycles": [],
                        },
                    ),
                ),
            ]
            for label, kwargs in cases:
                sub = tmp / re.sub(r"[^a-z0-9]+", "_", label.lower())
                sub.mkdir()
                scry_bin, leyline_bin, _ = make_stubs(sub, **kwargs)
                res = subprocess.run(
                    [str(ARCH_CHECK), "--repo", str(repo)],
                    env=dict(os.environ, SCRY_BIN=str(scry_bin), LEYLINE_BIN=str(leyline_bin)),
                    text=True,
                    capture_output=True,
                )
                self.assertNotEqual(res.returncode, 0, f"expected fail-closed for: {label}")

    def test_explicit_unresolvable_base_fails_closed(self):
        """Explicitly specified ARCH_CHECK_BASE or --base that cannot be resolved fails closed."""
        with tempfile.TemporaryDirectory(prefix="summonr-fence-test-") as td:
            tmp = pathlib.Path(td)
            repo = make_minimal_repo(tmp)
            scry_bin, leyline_bin, _ = make_stubs(tmp)

            res = subprocess.run(
                [str(ARCH_CHECK), "--repo", str(repo)],
                env=dict(
                    os.environ,
                    SCRY_BIN=str(scry_bin),
                    LEYLINE_BIN=str(leyline_bin),
                    ARCH_CHECK_BASE="refs/heads/does-not-exist",
                ),
                text=True,
                capture_output=True,
            )
            self.assertEqual(res.returncode, 2, res.stderr)

            res_cli = subprocess.run(
                [str(ARCH_CHECK), "--repo", str(repo), "--base", "refs/heads/nope"],
                env=dict(os.environ, SCRY_BIN=str(scry_bin), LEYLINE_BIN=str(leyline_bin)),
                text=True,
                capture_output=True,
            )
            self.assertEqual(res_cli.returncode, 2, res_cli.stderr)

    def test_missing_flag_argument_exits_2(self):
        """Missing argument to --repo or --base exits 2 cleanly."""
        for args in (["--repo"], ["--base"], ["--repo", ""]):
            res = subprocess.run(
                [str(ARCH_CHECK), *args],
                text=True,
                capture_output=True,
            )
            self.assertEqual(res.returncode, 2, f"args={args} stderr={res.stderr}")

    def test_pinned_rust_cycle_baseline_ratchet(self):
        """Pinned Rust baseline cycles pass; any new Rust cycle or Python cycle fails closed."""
        with tempfile.TemporaryDirectory(prefix="summonr-fence-test-") as td:
            tmp = pathlib.Path(td)
            repo = make_minimal_repo(tmp)
            pinned_path = "src/a.rs -> src/b.rs -> src/a.rs"
            extra_pinned = "src/c.rs -> src/d.rs -> src/c.rs"
            (repo / ".leyline-cycle-baseline.json").write_text(
                json.dumps(
                    {
                        "version": 1,
                        "python_cycles_allowed": 0,
                        "rust_cycles": [pinned_path, extra_pinned],
                    },
                    indent=2,
                ),
                encoding="utf-8",
            )

            # 1. Observed Rust cycles are a subset of baseline -> PASS and report ratchet opportunity.
            sub1 = tmp / "pass_baseline"
            sub1.mkdir()
            scry_ok, leyline_base, _ = make_stubs(
                sub1,
                leyline_exit=1,
                leyline_json={
                    "_meta": {"quarantined_symbols": []},
                    "ok": False,
                    "status": "cycles_detected",
                    "errors": [],
                    "cycles": [
                        {
                            "language": "rust",
                            "nodes": ["src/a.rs", "src/b.rs", "src/a.rs"],
                            "path": pinned_path,
                        }
                    ],
                },
            )
            res = subprocess.run(
                [str(ARCH_CHECK), "--repo", str(repo), "--json"],
                env=dict(os.environ, SCRY_BIN=str(scry_ok), LEYLINE_BIN=str(leyline_base)),
                text=True,
                capture_output=True,
            )
            self.assertEqual(res.returncode, 0, res.stderr)
            summary = json.loads(res.stdout)
            self.assertEqual(summary["rust_cycles_observed"], 1)
            self.assertEqual(summary["rust_cycles_resolved"], [extra_pinned])

            # 2. Newly introduced Rust cycle outside baseline -> FAIL CLOSED.
            sub2 = tmp / "fail_new_rust"
            sub2.mkdir()
            scry_ok, leyline_new_rust, _ = make_stubs(
                sub2,
                leyline_exit=1,
                leyline_json={
                    "_meta": {"quarantined_symbols": []},
                    "ok": False,
                    "status": "cycles_detected",
                    "errors": [],
                    "cycles": [
                        {
                            "language": "rust",
                            "nodes": ["src/a.rs", "src/b.rs", "src/a.rs"],
                            "path": pinned_path,
                        },
                        {
                            "language": "rust",
                            "nodes": ["src/x.rs", "src/y.rs", "src/x.rs"],
                            "path": "src/x.rs -> src/y.rs -> src/x.rs",
                        },
                    ],
                },
            )
            res = subprocess.run(
                [str(ARCH_CHECK), "--repo", str(repo)],
                env=dict(os.environ, SCRY_BIN=str(scry_ok), LEYLINE_BIN=str(leyline_new_rust)),
                text=True,
                capture_output=True,
            )
            self.assertNotEqual(res.returncode, 0, "new unbaselined Rust cycle must fail closed")

            # 3. Any Python cycle -> FAIL CLOSED immediately even with baseline present.
            sub3 = tmp / "fail_python"
            sub3.mkdir()
            scry_ok, leyline_py, _ = make_stubs(
                sub3,
                leyline_exit=1,
                leyline_json={
                    "_meta": {"quarantined_symbols": []},
                    "ok": False,
                    "status": "cycles_detected",
                    "errors": [],
                    "cycles": [
                        {
                            "language": "python",
                            "nodes": ["scripts/a.py", "scripts/b.py", "scripts/a.py"],
                            "path": "scripts/a.py -> scripts/b.py -> scripts/a.py",
                        }
                    ],
                },
            )
            res = subprocess.run(
                [str(ARCH_CHECK), "--repo", str(repo)],
                env=dict(os.environ, SCRY_BIN=str(scry_ok), LEYLINE_BIN=str(leyline_py)),
                text=True,
                capture_output=True,
            )
            self.assertNotEqual(res.returncode, 0, "Python cycle must fail closed")

    def test_threat3_policy_files_touched_git_mv_and_committed_base_diff(self):
        """Threat 3: policy_files_touched flags uncommitted edits, `git mv` renames,
        committed `<base>...HEAD` diffs, extended POLICY_PATHS, and surfaces advisory omens."""
        with tempfile.TemporaryDirectory(prefix="summonr-fence-test-") as td:
            tmp = pathlib.Path(td)
            repo = make_minimal_repo(tmp)
            scry_bin, leyline_bin, _ = make_stubs(tmp)

            # Create a base branch/tag and add policy files in a commit on HEAD so
            # committed `<base>...HEAD` diff is exercised.
            subprocess.run(["git", "-C", str(repo), "tag", "base-ref"], check=True)
            (repo / "scripts/check_jobs.py").write_text("# jobs check\n", encoding="utf-8")
            (repo / ".github/actions/custom").mkdir(parents=True)
            (repo / ".github/actions/custom/action.yml").write_text("name: custom\n", encoding="utf-8")
            subprocess.run(["git", "-C", str(repo), "add", "."], check=True)
            subprocess.run(["git", "-C", str(repo), "commit", "-q", "-m", "add policy files"], check=True)

            # `git mv` a policy file (staged rename) — `--no-renames` must still flag the original policy path!
            subprocess.run(
                ["git", "-C", str(repo), "mv", "scripts/check_jobs.py", "scripts/check_jobs_renamed.py"],
                check=True,
            )

            # Uncommitted edits to policy & Tier 1 oracle files.
            with (repo / ".scry-wards.toml").open("a", encoding="utf-8") as fh:
                fh.write("# comment\n")
            with (repo / "crates/summonr-authority/tests/tier1_authority_oracles.rs").open(
                "a", encoding="utf-8"
            ) as fh:
                fh.write("// comment\n")

            proc = subprocess.run(
                [str(ARCH_CHECK), "--repo", str(repo), "--base", "base-ref", "--json"],
                env=dict(os.environ, SCRY_BIN=str(scry_bin), LEYLINE_BIN=str(leyline_bin)),
                text=True,
                capture_output=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            data = json.loads(proc.stdout)
            self.assertTrue(data["ok"])
            self.assertTrue(data["requires_stage3_owner_review"])
            self.assertEqual(
                data["policy_files_touched"],
                [
                    ".github/actions/custom/action.yml",
                    ".scry-wards.toml",
                    "crates/summonr-authority/tests/tier1_authority_oracles.rs",
                    "scripts/check_jobs.py",
                ],
            )
            # Soft advisory omens surfaced without hard-failing.
            self.assertEqual(data["omens_count"], 1)
            self.assertEqual(data["omens"][0]["file"], "CHANGELOG.md")

    def test_threat4_manifest_evasion_workspace_inheritance_panels_and_strict_wards(self):
        """Threat 4: TOML-parsed checks catch [build-dependencies], [target.*.dependencies],
        renamed aliases, `{ workspace = true }` inheritance (package & path), panels/**/Cargo.toml,
        strict unknown `.scry-wards.toml` keys, `forbidden_deps`, and multiline/comment-split patterns."""
        with tempfile.TemporaryDirectory(prefix="summonr-fence-test-") as td:
            tmp = pathlib.Path(td)
            evasion_cases = [
                (
                    "build-dependencies",
                    '[package]\nname = "x"\n\n[build-dependencies]\n'
                    'summonr-test-support = { path = "../summonr-test-support" }\n',
                ),
                (
                    "target-dependencies",
                    '[package]\nname = "x"\n\n[target.\'cfg(unix)\'.dependencies]\n'
                    'summonr-test-support = { path = "../summonr-test-support" }\n',
                ),
                (
                    "renamed-alias",
                    '[package]\nname = "x"\n\n[dependencies]\n'
                    'helper = { package = "summonr-test-support", path = "../summonr-test-support" }\n',
                ),
                (
                    "target-build-renamed-alias",
                    '[package]\nname = "x"\n\n[target.\'cfg(unix)\'.build-dependencies]\n'
                    'helper = { package = "summonr-test-support", path = "../summonr-test-support" }\n',
                ),
            ]
            for label, toml_text in evasion_cases:
                manifest = tmp / f"{label}.toml"
                manifest.write_text(toml_text, encoding="utf-8")
                with self.assertRaises(AssertionError, msg=f"failed to catch {label}"):
                    check_crate_boundaries.check_manifest(manifest)

            # dev-dependencies is allowed.
            dev_ok = tmp / "dev-ok.toml"
            dev_ok.write_text(
                '[package]\nname = "x"\n\n[dev-dependencies]\n'
                'summonr-test-support = { path = "../summonr-test-support" }\n',
                encoding="utf-8",
            )
            check_crate_boundaries.check_manifest(dev_ok)

            # 1. `{ workspace = true }` inheritance via package and via path.
            repo_ws = make_minimal_repo(tmp / "ws_case")
            (repo_ws / "Cargo.toml").write_text(
                '[workspace]\nmembers = [".", "crates/*"]\n\n'
                '[workspace.dependencies]\n'
                'helper-pkg = { package = "summonr-test-support", path = "crates/summonr-test-support" }\n'
                'core-by-path = { path = "crates/summonr-core" }\n\n'
                '[package]\nname = "summonr"\nversion = "0.1.0"\n',
                encoding="utf-8",
            )
            (repo_ws / "crates/summonr-core/Cargo.toml").write_text(
                '[package]\nname = "summonr-core"\nversion = "0.1.0"\n\n'
                '[dependencies]\nhelper-pkg = { workspace = true }\n',
                encoding="utf-8",
            )
            with self.assertRaises(AssertionError, msg="workspace=true test-support leak must fail"):
                check_crate_boundaries.check_wards(repo_ws)

            # Fix test-support leak, then violate authority ward via workspace=true path inheritance.
            (repo_ws / "crates/summonr-core/Cargo.toml").write_text(
                '[package]\nname = "summonr-core"\nversion = "0.1.0"\n',
                encoding="utf-8",
            )
            (repo_ws / "crates/summonr-authority/Cargo.toml").write_text(
                '[package]\nname = "summonr-authority"\nversion = "0.1.0"\n\n'
                '[dependencies]\ncore-by-path = { workspace = true }\n',
                encoding="utf-8",
            )
            with self.assertRaises(AssertionError, msg="workspace=true path ward violation must fail"):
                check_crate_boundaries.check_wards(repo_ws)

            # 2. `panels/**/Cargo.toml` scanning.
            repo_panels = make_minimal_repo(tmp / "panels_case")
            (repo_panels / "panels/panels-model").mkdir(parents=True)
            (repo_panels / "panels/Cargo.toml").write_text(
                '[workspace]\nmembers = ["panels-model"]\n', encoding="utf-8"
            )
            (repo_panels / "panels/panels-model/Cargo.toml").write_text(
                '[package]\nname = "panels-model"\nversion = "0.1.0"\n\n'
                '[dependencies]\nsummonr-test-support = { path = "../../crates/summonr-test-support" }\n',
                encoding="utf-8",
            )
            with self.assertRaises(AssertionError, msg="panels/**/Cargo.toml leak must fail"):
                check_crate_boundaries.check_wards(repo_panels)

            # 3. Strict `.scry-wards.toml` unknown key rejection & `forbidden_deps`.
            repo_strict = make_minimal_repo(tmp / "strict_case")
            bad_wards = tmp / "strict_case/bad-wards.toml"
            bad_wards.write_text(
                'version = 1\nunknown_top = true\n', encoding="utf-8"
            )
            with self.assertRaises(AssertionError, msg="unknown top-level key must fail"):
                check_crate_boundaries.load_wards(repo_strict, wards_path=bad_wards)

            forbidden_wards = tmp / "strict_case/forbidden-wards.toml"
            forbidden_wards.write_text(
                'version = 1\n\n[[ward]]\ncrate = "crates/summonr-authority"\n'
                'forbidden_deps = ["crates/summonr-proto"]\n',
                encoding="utf-8",
            )
            with self.assertRaises(AssertionError, msg="forbidden_deps must be enforced"):
                check_crate_boundaries.check_wards(repo_strict, wards_path=forbidden_wards)

            # 4. Multiline & nested comment-split `pub use` / `use` patterns.
            repo_pat = make_minimal_repo(tmp / "pat_case")
            (repo_pat / "crates/summonr-core/src/keys.rs").write_text(
                "pub /* outer /* nested */ comment */ use\n"
                "  summonr_proto // line comment\n"
                "  :: *;\n",
                encoding="utf-8",
            )
            with self.assertRaises(AssertionError, msg="multiline/comment-split pub use must fail"):
                check_crate_boundaries.check_wards(repo_pat)

    def test_threat5_polyglot_python_cycle_gate(self):
        """Threat 5: arch-check.sh invokes `leyline --root <repo> graph-check --cycles`
        and fails closed when leyline reports a Python/Rust cycle."""
        with tempfile.TemporaryDirectory(prefix="summonr-fence-test-") as td:
            tmp = pathlib.Path(td)
            repo = make_minimal_repo(tmp)
            scry_ok, leyline_cycle, log_file = make_stubs(
                tmp,
                leyline_exit=1,
                leyline_json={
                    "_meta": {"quarantined_symbols": []},
                    "ok": False,
                    "status": "cycles_detected",
                    "cycles": [["scripts/a.py", "scripts/b.py", "scripts/a.py"]],
                },
            )
            res = subprocess.run(
                [str(ARCH_CHECK), "--repo", str(repo)],
                env=dict(os.environ, SCRY_BIN=str(scry_ok), LEYLINE_BIN=str(leyline_cycle)),
                text=True,
                capture_output=True,
            )
            self.assertNotEqual(res.returncode, 0, "leyline cycle must fail closed")
            logged = log_file.read_text(encoding="utf-8")
            self.assertIn("graph-check --cycles --format json", logged)

    def test_threat7_resource_bounds_and_no_private_paths(self):
        """Threat 7: bounded --commits default, rejects unbounded commits, and zero
        private home paths or /tmp cargo target dirs in fence/policy/CI files."""
        private_path_re = re.compile(r"(/home/|/Users/|CARGO_TARGET_DIR\s*=\s*/tmp)")
        for path in (
            ARCH_CHECK,
            WARDS_FILE,
            BASELINE_FILE,
            ROOT / "scripts/check_crate_boundaries.py",
            CI_FILE,
        ):
            text = path.read_text(encoding="utf-8")
            self.assertIsNone(
                private_path_re.search(text),
                f"private path or /tmp target dir found in {path}",
            )

        with tempfile.TemporaryDirectory(prefix="summonr-fence-test-") as td:
            tmp = pathlib.Path(td)
            repo = make_minimal_repo(tmp)
            scry_ok, leyline_ok, _ = make_stubs(tmp)
            res = subprocess.run(
                [str(ARCH_CHECK), "--repo", str(repo)],
                env=dict(
                    os.environ,
                    SCRY_BIN=str(scry_ok),
                    LEYLINE_BIN=str(leyline_ok),
                    ARCH_CHECK_COMMITS="99999",
                ),
                text=True,
                capture_output=True,
            )
            self.assertEqual(res.returncode, 2, "unbounded ARCH_CHECK_COMMITS must fail with exit 2")

    def test_leyline_symlinked_and_quarantined_files_fail_closed(self):
        """Finding 1: symlinked_files and quarantined_files fail closed (exit 1) when
        non-empty or non-list, even when all cycles are in the pinned Rust baseline."""
        with tempfile.TemporaryDirectory(prefix="summonr-fence-test-") as td:
            tmp = pathlib.Path(td)
            repo = make_minimal_repo(tmp)
            pinned_path = "src/a.rs -> src/b.rs -> src/a.rs"
            (repo / ".leyline-cycle-baseline.json").write_text(
                json.dumps(
                    {
                        "version": 1,
                        "python_cycles_allowed": 0,
                        "rust_cycles": [pinned_path],
                    },
                    indent=2,
                ),
                encoding="utf-8",
            )
            pinned_cycle = {
                "language": "rust",
                "nodes": ["src/a.rs", "src/b.rs", "src/a.rs"],
                "path": pinned_path,
            }

            fail_cases = [
                (
                    "pinned_baseline_with_symlinked_files",
                    dict(
                        leyline_exit=1,
                        leyline_json={
                            "_meta": {"quarantined_symbols": []},
                            "ok": False,
                            "status": "cycles_detected",
                            "errors": [],
                            "cycles": [pinned_cycle],
                            "symlinked_files": ["scripts/link.py"],
                        },
                    ),
                ),
                (
                    "pinned_baseline_with_quarantined_files",
                    dict(
                        leyline_exit=1,
                        leyline_json={
                            "_meta": {"quarantined_symbols": []},
                            "ok": False,
                            "status": "cycles_detected",
                            "errors": [],
                            "cycles": [pinned_cycle],
                            "quarantined_files": ["scripts/bad.py"],
                        },
                    ),
                ),
                (
                    "symlinked_files_non_list",
                    dict(
                        leyline_exit=0,
                        leyline_json={
                            "_meta": {"quarantined_symbols": []},
                            "ok": True,
                            "status": "ok",
                            "errors": [],
                            "cycles": [],
                            "symlinked_files": "scripts/link.py",
                        },
                    ),
                ),
                (
                    "quarantined_files_non_list",
                    dict(
                        leyline_exit=0,
                        leyline_json={
                            "_meta": {"quarantined_symbols": []},
                            "ok": True,
                            "status": "ok",
                            "errors": [],
                            "cycles": [],
                            "quarantined_files": {"file": "scripts/bad.py"},
                        },
                    ),
                ),
            ]
            for label, kwargs in fail_cases:
                sub = tmp / label
                sub.mkdir()
                scry_ok, leyline_bad, _ = make_stubs(sub, **kwargs)
                res = subprocess.run(
                    [str(ARCH_CHECK), "--repo", str(repo)],
                    env=dict(os.environ, SCRY_BIN=str(scry_ok), LEYLINE_BIN=str(leyline_bad)),
                    text=True,
                    capture_output=True,
                )
                self.assertEqual(res.returncode, 1, f"expected exit 1 for {label}: {res.stderr}")

            # Empty lists with pinned baseline still pass.
            sub_ok = tmp / "empty_lists_ok"
            sub_ok.mkdir()
            scry_ok, leyline_ok, _ = make_stubs(
                sub_ok,
                leyline_exit=1,
                leyline_json={
                    "_meta": {"quarantined_symbols": []},
                    "ok": False,
                    "status": "cycles_detected",
                    "errors": [],
                    "cycles": [pinned_cycle],
                    "symlinked_files": [],
                    "quarantined_files": [],
                },
            )
            res = subprocess.run(
                [str(ARCH_CHECK), "--repo", str(repo)],
                env=dict(os.environ, SCRY_BIN=str(scry_ok), LEYLINE_BIN=str(leyline_ok)),
                text=True,
                capture_output=True,
            )
            self.assertEqual(res.returncode, 0, res.stderr)

    def test_ci_workflow_leyline_cli_scry_deps_and_fail_closed_default(self):
        """Finding 2: ci.yml installs leyline-cli, installs Linux build deps for scry,
        and fails closed by default without silent available=false skipping."""
        ci_text = CI_FILE.read_text(encoding="utf-8")
        self.assertIn("leyline-cli", ci_text)
        self.assertIsNone(
            re.search(r"cargo install[^\n]*\bleyline\s*$", ci_text, re.MULTILINE),
            "ci.yml must install leyline-cli, not bare leyline",
        )
        for dep in (
            "pkg-config",
            "libxkbcommon-dev",
            "libwayland-dev",
            "libxcb1-dev",
            "libvulkan-dev",
        ):
            self.assertIn(dep, ci_text, f"ci.yml missing Linux build dep {dep} for scry")
        self.assertNotIn("available=false", ci_text)
        self.assertNotIn("steps.arch-tools.outputs.available", ci_text)
        self.assertIn("ARCH_CHECK_ALLOW_UNPROVISIONED", ci_text)

    def test_dotfile_policy_prefix_stripping(self):
        """Finding 3: dotfiles like ./.custom-policy.toml passed via ARCH_CHECK_WARDS
        or policy_files retain their leading dot in policy_files_touched."""
        with tempfile.TemporaryDirectory(prefix="summonr-fence-test-") as td:
            tmp = pathlib.Path(td)
            repo = make_minimal_repo(tmp)
            scry_ok, leyline_ok, _ = make_stubs(tmp)

            custom_wards = repo / ".custom-policy.toml"
            custom_wards.write_text(
                'version = 1\n'
                'policy_files = ["./.custom-policy.toml", "./.extra-policy.toml"]\n',
                encoding="utf-8",
            )
            extra_policy = repo / ".extra-policy.toml"
            extra_policy.write_text("# extra dotfile policy\n", encoding="utf-8")

            proc = subprocess.run(
                [str(ARCH_CHECK), "--repo", str(repo), "--json"],
                cwd=str(repo),
                env=dict(
                    os.environ,
                    SCRY_BIN=str(scry_ok),
                    LEYLINE_BIN=str(leyline_ok),
                    ARCH_CHECK_WARDS="./.custom-policy.toml",
                ),
                text=True,
                capture_output=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            data = json.loads(proc.stdout)
            self.assertIn(".custom-policy.toml", data["policy_files_touched"])
            self.assertIn(".extra-policy.toml", data["policy_files_touched"])
            self.assertNotIn("custom-policy.toml", data["policy_files_touched"])
            self.assertNotIn("extra-policy.toml", data["policy_files_touched"])

    def test_use_colon_colon_and_brace_glob_normalization(self):
        """Finding 4: use:: and brace-glob (::{*}, ::{Foo, *}) variants are normalized
        and caught by forbidden_pattern / facade checks."""
        self.assertEqual(
            check_crate_boundaries.normalize_rust_fragment("use::summonr_core::*;"),
            "use summonr_core::*;",
        )
        self.assertEqual(
            check_crate_boundaries.normalize_rust_fragment("pub use::summonr_proto::*;"),
            "pub use summonr_proto::*;",
        )
        self.assertEqual(
            check_crate_boundaries.normalize_rust_fragment("use summonr_core::{*};"),
            "use summonr_core::*;",
        )
        self.assertEqual(
            check_crate_boundaries.normalize_rust_fragment("pub use summonr_proto:: { Foo , * };"),
            "pub use summonr_proto::*;",
        )
        # Non-glob brace import must not be collapsed to ::*.
        self.assertEqual(
            check_crate_boundaries.normalize_rust_fragment("use summonr_core::{Foo, Bar};"),
            "use summonr_core::{Foo, Bar};",
        )

        with tempfile.TemporaryDirectory(prefix="summonr-fence-test-") as td:
            tmp = pathlib.Path(td)
            main_variants = [
                ("use_colon_colon", "use::summonr_core::*;\nmod cli;\nfn main() {}\n"),
                ("brace_glob_only", "use summonr_core::{*};\nmod cli;\nfn main() {}\n"),
                ("brace_glob_ws", "use summonr_core:: { Foo, * };\nmod cli;\nfn main() {}\n"),
            ]
            for label, content in main_variants:
                repo = make_minimal_repo(tmp / label)
                (repo / "src/main.rs").write_text(content, encoding="utf-8")
                with self.assertRaises(AssertionError, msg=f"failed to catch {label}"):
                    check_crate_boundaries.check_wards(repo)

            core_variants = [
                ("pub_use_colon_colon", "pub use::summonr_proto::*;\n"),
                ("pub_use_brace_glob", "pub use summonr_proto::{Foo, *};\n"),
                ("pub_use_brace_glob_ws", "pub use summonr_proto:: { Foo , * };\n"),
            ]
            for label, content in core_variants:
                repo = make_minimal_repo(tmp / label)
                (repo / "crates/summonr-core/src/keys.rs").write_text(content, encoding="utf-8")
                with self.assertRaises(AssertionError, msg=f"failed to catch {label}"):
                    check_crate_boundaries.check_wards(repo)

    def test_raw_c_strings_and_ident_prefix_boundary(self):
        """Finding 5: cr#"..."# and cr"..." raw C-strings are handled properly, and
        identifiers ending in r/b/br/c/cr are not misread as raw string prefixes."""
        # Raw C-string preserves its literal contents while stripping trailing comments.
        stripped = check_crate_boundaries.strip_rust_comments(
            'let s = cr#"use summonr_core::*;"#; // trailing comment'
        )
        self.assertIn('cr#"use summonr_core::*;"#', stripped)
        self.assertNotIn("trailing comment", stripped)

        # Comment delimiters inside cr#"..."# and cr"..." do not swallow following real code.
        for label, literal in (
            ("cr_hash_block", 'cr#"/*"#'),
            ("cr_plain_block", 'cr"/*"'),
        ):
            with tempfile.TemporaryDirectory(prefix="summonr-fence-test-") as td:
                repo = make_minimal_repo(pathlib.Path(td))
                (repo / "src/main.rs").write_text(
                    f'let s = {literal};\nuse summonr_core::*;\nlet e = "*/";\nmod cli;\nfn main() {{}}\n',
                    encoding="utf-8",
                )
                with self.assertRaises(AssertionError, msg=f"failed to catch code after {label}"):
                    check_crate_boundaries.check_wards(repo)

        # Identifiers ending in r/br/cr must not be misread as raw string prefixes.
        for ident in ("foo_r", "foo_br", "foo_cr"):
            src = f'my_macro!({ident}#"a\\"b" /* strip_me */)'
            res = check_crate_boundaries.strip_rust_comments(src)
            self.assertNotIn(
                "strip_me",
                res,
                f"identifier {ident} was misread as a raw string prefix: {res!r}",
            )


if __name__ == "__main__":
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(PrePrFenceTests)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    sys.exit(0 if result.wasSuccessful() else 1)
