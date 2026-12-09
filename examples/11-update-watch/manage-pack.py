"""Owner-run installer and uninstaller for Update Watch."""

import difflib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parent
RITUAL = "update-watch"
UNIT = "summonr-update-watch"
START = "# BEGIN managed Update Watch commands\n"
END = "# END managed Update Watch commands\n"
SYSTEMD = ["systemctl", "--user"]
READ_COMMANDS = (
    "uw-pending-repo", "uw-pending-aur", "uw-last-upgrade", "uw-reboot-pending",
    "uw-gpu-busy", "uw-tool-versions", "uw-news",
)


class PackError(Exception):
    pass


def read_config(path):
    try:
        return path.read_bytes().decode("utf-8")
    except FileNotFoundError:
        return None


def atomic_write(path, text):
    try:
        mode = stat.S_IMODE(path.stat().st_mode)
    except FileNotFoundError:
        mode = 0o600
    with tempfile.NamedTemporaryFile(dir=path.parent, prefix=".update-watch-", delete=False) as out:
        staged = Path(out.name)
        try:
            out.write(text.encode("utf-8"))
            out.close()
            staged.chmod(mode)
            staged.replace(path)
        finally:
            staged.unlink(missing_ok=True)


def confirm():
    if input("Apply this plan? Type yes to continue. ").strip() != "yes":
        raise PackError("Declined. No changes made.")


def systemd_quote(text):
    if any(char in text for char in ("\0", "\r", "\n")):
        raise PackError("systemd paths and values must fit on one line")
    return json.dumps(text.replace("%", "%%"), ensure_ascii=False)


def commands_for_install(bindir):
    source = (ROOT / "config.fragment.yaml").read_text(encoding="utf-8")
    commands = source.split("commands:\n", 1)[1]
    return re.sub(
        r"(?m)^    program: .*/([^/\n]+)$",
        lambda match: "    program: " + json.dumps(str(bindir / match[1]), ensure_ascii=False),
        commands,
    )


def merge(before, commands):
    entire = START + "commands:\n" + commands + END
    inside = "  " + START + commands + "  " + END
    for block in (inside, entire):
        if before.count(block) == 1:
            return before, block

    def ambiguous():
        print("Merge the rendered entries into config.yaml and rerun.")
        print("Use this marked block inside an existing commands mapping:")
        print(inside, end="")
        print("For a config without commands, use this top-level block instead:")
        print(entire, end="")
        raise PackError("Could not safely merge the command fragment.")

    if START.strip() in before or END.strip() in before:
        ambiguous()
    lines = before.splitlines(keepends=True)
    top = [
        (index, line) for index, line in enumerate(lines)
        if line.strip() and not line[0].isspace() and not line.startswith("#")
    ]
    key = re.compile(r"([A-Za-z0-9_.-]+):(?=\s|$)")
    if any(not key.match(line) for _, line in top):
        ambiguous()
    headers = [(index, line) for index, line in top if key.match(line)[1] == "commands"]
    if not headers:
        block = ("\n" if before and not before.endswith("\n") else "") + entire
        return before + block, block
    if len(headers) != 1:
        ambiguous()
    index, header = headers[0]
    if not re.fullmatch(r"commands:[ \t]*(?:#[^\n]*)?\n", header):
        ambiguous()
    end = next((i for i, _ in top if i > index), len(lines))
    existing = set()
    for line in lines[index + 1:end]:
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        indent = len(line) - len(line.lstrip(" "))
        if indent == 2 and (match := key.match(line[2:])):
            existing.add(match[1])
        elif indent < 4 or not existing:
            ambiguous()
    managed = set(re.findall(r"(?m)^  ([A-Za-z0-9_.-]+):$", commands))
    if not existing or existing & managed:
        ambiguous()
    return "".join(lines[:index + 1]) + inside + "".join(lines[index + 1:]), inside


class Installation:
    def __init__(self):
        self.dry = os.environ.get("UW_DRY_SYSTEMD") == "1"
        self.home = Path.home().resolve()
        requested_home = os.environ.get("SUMMONR_HOME")
        self.summonr_home = Path(requested_home).resolve() if requested_home else None
        if self.dry and (self.summonr_home is None or not os.environ.get("XDG_CONFIG_HOME")):
            raise PackError("Use a temporary SUMMONR_HOME and XDG_CONFIG_HOME with UW_DRY_SYSTEMD=1.")
        self.xdg_config = self.xdg("XDG_CONFIG_HOME", ".config")
        self.xdg_state = self.xdg("XDG_STATE_HOME", ".local/state")
        self.units = self.xdg_config / "systemd/user"
        self.pack = self.xdg("XDG_DATA_HOME", ".local/share") / "update-watch"
        self.briefs = self.xdg_state / "update-watch"
        self.manifest_path = self.pack / "install.json"
        config_dir = self.summonr_home / "config" if self.summonr_home else self.xdg_config / "summonr"
        self.config = (config_dir / "config.yaml").resolve()
        found = shutil.which(os.environ.get("UW_SUMMONR_BIN", "summonr"))
        if found is None:
            raise PackError("Summonr is missing from PATH. Set UW_SUMMONR_BIN to its executable.")
        self.binary = str(Path(found).resolve())
        self.llama_root = Path(os.environ.get("UW_LLAMA_ROOT", self.home / ".local/share/llama.cpp")).resolve()
        self.env = {**os.environ, "UW_LLAMA_ROOT": str(self.llama_root)}
        if self.summonr_home is not None:
            self.env["SUMMONR_HOME"] = str(self.summonr_home)

    def xdg(self, name, fallback):
        base = self.summonr_home if self.dry else self.home
        return Path(os.environ.get(name) or base / fallback).resolve()

    def cli(self, *args, allowed=(0,), env=None):
        argv = [self.binary, *map(str, args), "--json"]
        result = subprocess.run(argv, text=True, capture_output=True, env=env or self.env, timeout=30)
        if result.returncode not in allowed:
            raise PackError(f"{shlex.join(argv)} exited {result.returncode}: {result.stdout.strip()} {result.stderr.strip()}")
        return json.loads(result.stdout)["data"]

    def systemd(self, *args):
        if not self.dry:
            subprocess.run([*SYSTEMD, *args], env=self.env, check=True, timeout=30)

    def rendered_ritual(self):
        text = (ROOT / "update-watch.yaml").read_text(encoding="utf-8")
        text = text.replace("/home/OWNER/.local/state/update-watch", json.dumps(str(self.briefs)))
        model = os.environ.get("UW_MODEL", "openai/local-worker")
        if not re.fullmatch(r"[^/\s]+/\S+", model):
            raise PackError("UW_MODEL must be written as provider/model")
        return text.replace("model: openai/local-worker", f"model: {json.dumps(model)}", 1)

    def service(self):
        template = (ROOT / "systemd" / f"{UNIT}.service").read_text(encoding="utf-8")
        exe = systemd_quote(self.binary.replace("$", "$$"))
        service_env = {
            "UW_LLAMA_ROOT": str(self.llama_root),
            "XDG_CONFIG_HOME": str(self.xdg_config),
            "XDG_STATE_HOME": str(self.xdg_state),
        }
        if self.summonr_home is not None:
            service_env["SUMMONR_HOME"] = str(self.summonr_home)
        env_lines = "".join(f"Environment={systemd_quote(f'{k}={v}')}\n" for k, v in service_env.items())
        return template.replace("ExecStart=/usr/bin/env summonr", env_lines + f"ExecStart={exe}", 1)

    def grants(self):
        grants = [("cmd", "read", f"command={name}") for name in READ_COMMANDS]
        return grants + [
            # The brief and the notification write unheld; the update keeps the
            # default `hold: always` floor on top of the ritual's own `hold: true`.
            ("cmd", "write", "command=notify", "never"),
            ("cmd", "write", "command=run-update"),
            ("http", "get_text", "origin=https://archlinux.org"),
            ("http", "get_json", "origin=https://api.github.com"),
            ("file", "write_text", f"root={self.briefs}", "never"),
        ]

    def dry_core_artifacts(self):
        home = self.summonr_home
        if not self.dry or home is None or not home.is_relative_to(Path(tempfile.gettempdir())):
            return [], []
        state = home / "state"
        runtime = home / "run"
        if any(path.exists() or path.is_symlink() for path in (state, runtime)):
            return [], []
        if len(os.fsencode(runtime / "core.sock")) > 100:
            return [], []
        keys = [home / "config" / name for name in ("core.key", "core.pub")]
        new_keys = [str(path) for path in keys if not path.exists() and not path.is_symlink()]
        return [str(state), str(runtime)], new_keys

    def save_manifest(self, manifest):
        atomic_write(self.manifest_path, json.dumps(manifest, indent=2) + "\n")

    def install(self):
        bindir = self.pack / "bin"
        ritual = self.pack / f"{RITUAL}.yaml"
        service = self.units / f"{UNIT}.service"
        timer = self.units / f"{UNIT}.timer"
        if any(path.exists() or path.is_symlink() for path in (self.pack, service, timer)):
            raise PackError("Update Watch's install directory or a unit already exists.")
        before = read_config(self.config)
        candidate, block = merge(before or "", commands_for_install(bindir))
        rendered = self.rendered_ritual()
        rendered_service = self.service()
        with tempfile.TemporaryDirectory(prefix="uw-install-check-") as temp:
            check = Path(temp)
            (check / "config").mkdir()
            (check / "config/config.yaml").write_text(candidate, encoding="utf-8")
            draft = check / "update-watch.yaml"
            draft.write_text(rendered, encoding="utf-8")
            self.cli("compile", draft, env={**self.env, "SUMMONR_HOME": temp})

        items = [(source, bindir / source.name) for source in sorted((ROOT / "bin").glob("uw*"))]
        directories = set()
        for path in (bindir, self.briefs, self.units, self.config.parent):
            while not path.exists():
                directories.add(path)
                path = path.parent
        planned_grants = self.grants()
        for directory in sorted(directories):
            print(f"Create directory {directory}")
        for src, dest in items:
            print(f"Copy {src.name} to {dest}")
        for path in (ritual, service, timer, self.manifest_path):
            print(f"Write {path}")
        print(f"Review configuration diff for {self.config}")
        for line in difflib.unified_diff(
            (before or "").splitlines(), candidate.splitlines(),
            fromfile="config.yaml", tofile="config.yaml with Update Watch", n=0, lineterm="",
        ):
            print(line)
        print(shlex.join([self.binary, "core", "restart"]))
        print(shlex.join([self.binary, "inscribe", str(ritual)]))
        for grant in planned_grants:
            print(shlex.join([self.binary, *grant_args("allow", grant)]))
        self.show_systemd("daemon-reload")
        self.show_systemd("enable", "--now", timer.name)
        confirm()

        if before != read_config(self.config):
            raise PackError("config.yaml changed after the review. Rerun to review the new diff.")
        disposable_dirs, disposable_files = self.dry_core_artifacts()
        self.pack.mkdir(parents=True, exist_ok=False)
        manifest = {
            "config": str(self.config), "block": block, "new_config": before is None,
            "units": str(self.units), "dry": self.dry, "summonr_home": str(self.summonr_home),
            "disposable_dirs": disposable_dirs, "disposable_files": disposable_files,
            "files": [str(path) for _, path in items] + [str(ritual), str(service), str(timer)],
            "directories": list(map(str, sorted(directories, key=lambda path: (-len(path.parts), path)))),
            "grants": [],
        }
        self.save_manifest(manifest)
        try:
            for directory in (bindir, self.briefs, self.units, self.config.parent):
                directory.mkdir(parents=True, exist_ok=True)
            for source, target in items:
                shutil.copy2(source, target)
            atomic_write(ritual, rendered)
            atomic_write(self.config, candidate)
            self.cli("core", "restart")
            self.cli("inscribe", ritual)
            existing = self.cli("rituals", "read", RITUAL)["grants"]
            for reagent, action, scope in planned_grants:
                field, val = scope.split("=", 1)
                atom = {"reagent": reagent, "action": action, "on": {field: val}, "into": {}}
                if atom in existing:
                    continue
                grant = (reagent, action, scope)
                self.cli(*grant_args("allow", grant))
                manifest["grants"].append(grant)
                self.save_manifest(manifest)
            atomic_write(service, rendered_service)
            atomic_write(timer, (ROOT / "systemd" / timer.name).read_text(encoding="utf-8"))
            self.systemd("daemon-reload")
            self.systemd("enable", "--now", timer.name)
        except Exception:
            print(f"Partial installation recorded at {self.manifest_path}. Use uninstall.sh to clean up.", file=sys.stderr)
            raise
        print(f"Update Watch installed. Brief directory: {self.briefs}")

    def show_systemd(self, *args):
        print(("Dry systemd: " if self.dry else "") + shlex.join([*SYSTEMD, *args]))

    def uninstall(self):
        manifest = json.loads(self.manifest_path.read_text(encoding="utf-8"))
        if (manifest["config"], manifest["units"], manifest["dry"], manifest["summonr_home"]) != (
            str(self.config), str(self.units), self.dry, str(self.summonr_home),
        ):
            raise PackError("Use the same Summonr home, XDG directories and dry-systemd setting as install.")
        current = read_config(self.config)
        block = manifest["block"]
        if current is not None and current.count(block) == 1:
            restored = current.replace(block, "", 1)
        elif current is None or (START.strip() not in current and END.strip() not in current):
            restored = current
        else:
            raise PackError(f"The managed block changed in {self.config}. Restore the recorded block before removing the pack.")

        self.show_systemd("disable", "--now", f"{UNIT}.timer")
        for grant in manifest["grants"]:
            print(shlex.join([self.binary, *grant_args("disallow", grant)]))
        print(f"Remove only the managed block from {self.config}")
        core_action = "stop" if manifest["disposable_dirs"] else "restart"
        print(shlex.join([self.binary, "core", core_action]))
        remove_files = manifest["files"] + manifest["disposable_files"]
        for path in (*remove_files, str(self.manifest_path), *manifest["disposable_dirs"]):
            print(f"Remove {path}")
        for directory in manifest["directories"]:
            print(f"Remove {directory} if empty")
        self.show_systemd("daemon-reload")
        confirm()

        if current != read_config(self.config):
            raise PackError("config.yaml changed after the review. Rerun to review the current state.")
        if (self.units / f"{UNIT}.timer").exists():
            self.systemd("disable", "--now", f"{UNIT}.timer")
        for grant in list(manifest["grants"]):
            self.cli(*grant_args("disallow", grant))
            manifest["grants"].remove(grant)
            self.save_manifest(manifest)
        if restored != current:
            if manifest["new_config"] and not restored:
                self.config.unlink()
            else:
                atomic_write(self.config, restored)
        self.cli("core", core_action)
        for path in manifest["disposable_dirs"]:
            temporary = Path(path)
            if temporary.is_dir() and not temporary.is_symlink():
                shutil.rmtree(temporary)
        for path in remove_files:
            Path(path).unlink(missing_ok=True)
        self.systemd("daemon-reload")
        self.manifest_path.unlink()
        for path in manifest["directories"]:
            try:
                Path(path).rmdir()
            except OSError:
                continue  # The directory may hold pre-existing or newly written owner data.
        print("Update Watch pack removed.")


def grant_args(verb, grant):
    reagent, action, scope, *hold = grant
    args = (verb, RITUAL, "--from", reagent, "--select", action, "--on", scope)
    if verb == "allow" and hold:
        args += ("--hold", hold[0])
    return args


if __name__ == "__main__":
    try:
        if sys.argv[1:] not in (["install"], ["uninstall"]):
            raise PackError("Use install.sh or uninstall.sh without arguments.")
        getattr(Installation(), sys.argv[1])()
    except (PackError, OSError, ValueError, subprocess.SubprocessError, EOFError) as error:
        print(f"Update Watch: {error}", file=sys.stderr)
        raise SystemExit(1)
