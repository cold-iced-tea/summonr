"""Read-only update-watch checks and the separately held terminal launcher."""

from datetime import date, datetime, timezone
from email.utils import parsedate_to_datetime
from hashlib import sha256
from html.parser import HTMLParser
import json
import os
from pathlib import Path
import re
import shlex
import stat
import subprocess
import sys
from xml.etree import ElementTree


class CheckError(Exception):
    """A check failed before it could produce a trustworthy result."""


class Source:
    def __init__(self):
        fixture = os.environ.get("UW_FIXTURES")
        if fixture == "":
            raise CheckError("UW_FIXTURES needs a directory")
        self.fixtures = Path(fixture) if fixture is not None else None

    def read_fixture(self, name):
        return (self.fixtures / name).read_text(encoding="utf-8")

    def command(self, *argv, fixture_name=None):
        if self.fixtures is None:
            return subprocess.run(
                argv, capture_output=True, encoding="utf-8", check=False,
                env={**os.environ, "LC_ALL": "C"}, stdin=subprocess.DEVNULL,
            )
        name = fixture_name or argv[0]
        stdout = self.read_fixture(f"{name}.out")
        status = int(self.read_fixture(f"{name}.exit").strip())
        error = self.fixtures / f"{name}.err"
        stderr = error.read_text(encoding="utf-8") if error.exists() else ""
        return subprocess.CompletedProcess(argv, status, stdout, stderr)


REPO = ("checkupdates", "--nocolor")
AUR = ("yay", "-Qua")
PENDING_LINE = re.compile(r"(.+?)\s+(\S+)\s+->\s+(\S+)")


def command_error(result):
    name = result.args[0]
    detail = (result.stderr or result.stdout).strip()
    message = f"{name} failed (exit {result.returncode})"
    return CheckError(f"{message}: {detail}" if detail else message)


def checked_output(source, *argv):
    result = source.command(*argv)
    if result.returncode:
        raise command_error(result)
    return result.stdout


def pending(source, argv):
    result = source.command(*argv)
    if argv == REPO and result.returncode == 2:
        return [], []
    if result.returncode:
        raise command_error(result)
    lines = [line for line in result.stdout.splitlines() if line.strip()]
    packages = []
    for line in lines:
        match = PENDING_LINE.fullmatch(line.strip())
        if match is None:
            raise CheckError(f"{argv[0]} returned an invalid update line: {line!r}")
        name, before, after = match.groups()
        if argv == AUR:
            name = name.removeprefix("aur/")
        if not name:
            raise CheckError(f"{argv[0]} returned an empty package name")
        packages.append({"name": name, "from": before, "to": after})
    return lines, packages


def digest_lines(lines):
    return sha256("".join(line + "\n" for line in sorted(lines)).encode("utf-8")).hexdigest()


def pending_report(source, argv, snapshot=False):
    try:
        lines, packages = pending(source, argv)
    except (CheckError, OSError, ValueError) as error:
        return {"ok": False, "packages": [], "error": str(error)}
    result = {"ok": True, "packages": packages, "error": None}
    if snapshot:
        result["digest"] = digest_lines(lines)
    return result


def pending_repo(source, mode=None):
    return pending_report(source, REPO, mode == "--snapshot")


def pending_aur(source, mode=None):
    return pending_report(source, AUR, mode == "--snapshot")


def pending_digest(source, expected_repo=None, expected_aur=None):
    repo, _ = pending(source, REPO)
    aur, _ = pending(source, AUR)
    if expected_repo is not None and (digest_lines(repo), digest_lines(aur)) != (expected_repo, expected_aur):
        raise CheckError("pending updates changed since the brief was gathered")
    return digest_lines(repo + aur)


LOG_ENTRY = re.compile(r"\[([^\]]+)\] \[([^\]]+)\] (.*)")
PACKAGE_EVENT = re.compile(r"(?:upgraded|downgraded|installed|removed|reinstalled) (\S+) \(")


def last_upgrade(source, mode=None):
    start = None
    changes = set()
    in_upgrade = False
    path = source.fixtures / "pacman.log" if source.fixtures is not None else Path("/var/log/pacman.log")
    with path.open(encoding="utf-8") as log:
        for line in log:
            entry = LOG_ENTRY.fullmatch(line.rstrip("\n"))
            if entry is None:
                continue
            stamp, process, message = entry.groups()
            if process == "PACMAN" and message == "starting full system upgrade":
                start = datetime.fromisoformat(stamp).isoformat()
                changes.clear()
                in_upgrade = True
            elif in_upgrade:
                if (process == "PACMAN" and message.startswith("Running ")) or (
                    process == "ALPM" and message == "transaction completed"
                ):
                    in_upgrade = False
                elif process == "ALPM" and (change := PACKAGE_EVENT.match(message)):
                    changes.add(change[1])
    result = {"at": start, "changed": len(changes)}
    if mode == "--brief":
        checked_on = (
            date.fromisoformat(source.read_fixture("checked-on").strip())
            if source.fixtures is not None else date.today()
        )
        result["checked_on"] = checked_on.isoformat()
    return result


def package_owners(source, path, fixture_name=None):
    reply = source.command("pacman", "-Qo", "--", str(path), fixture_name=fixture_name)
    if reply.returncode:
        return []
    record = re.compile(rf"{re.escape(str(path))}/? is owned by (\S+) (\S+)")
    return [match.groups() for line in reply.stdout.splitlines() if (match := record.fullmatch(line))]


def reboot_pending(source):
    running = (
        source.read_fixture("uname") if source.fixtures is not None
        else checked_output(source, "uname", "-r")
    ).strip()
    if not running or running in {".", ".."} or Path(running).name != running:
        raise CheckError("could not determine the running kernel release")
    modules = Path("/usr/lib/modules") / running
    present = (
        running in source.read_fixture("modules.out").splitlines()
        if source.fixtures is not None else modules.is_dir()
    )
    owners = package_owners(source, modules) if present else []
    if len(owners) > 1:
        # Kernel and headers packages can share the directory. The image
        # identifies the kernel package that supplies this release.
        owners = package_owners(source, modules / "vmlinuz", "pacman-vmlinuz")
    package, installed = owners[0] if len(owners) == 1 else (None, None)
    return {"running": running, "package": package, "installed": installed, "pending": not present}


GPU_PROGRAMS = {
    "llama-server", "loom-serve", "llama-bench", "benchmark",
    "benchmark-runner", "bench-runner", "run-benchmark",
}


def gpu_busy(source):
    running = set()
    for line in checked_output(source, "ps", "-eo", "comm=,args=").splitlines():
        parts = line.split(maxsplit=3)
        if not parts:
            continue
        candidates = [Path(word).name for word in parts[:2]]
        # An interpreted benchmark may report python as its process name.
        if len(parts) > 2 and re.fullmatch(r"python(?:3(?:\.\d+)?)?|(?:ba)?sh", candidates[0]):
            candidates.append(Path(parts[2]).name)
        for candidate in candidates:
            stem = candidate.removesuffix(".py").removesuffix(".sh").replace("_", "-")
            if stem in GPU_PROGRAMS:
                running.add(candidate)
    return {"busy": bool(running), "why": sorted(running)}


LLAMA_BUILD = re.compile(r"llama-b([0-9]+)")


def running_llama_paths(source):
    if source.fixtures is not None:
        for line in checked_output(source, "ps", "-eo", "comm=,args=").splitlines():
            parts = line.split(maxsplit=2)
            if len(parts) > 1 and parts[0] == "llama-server":
                yield Path(parts[1])
        return
    for process in Path("/proc").glob("[0-9]*"):
        try:
            if (process / "comm").read_text(encoding="utf-8").strip() == "llama-server":
                yield (process / "exe").readlink()
        except (ProcessLookupError, FileNotFoundError, PermissionError):
            continue


def build_root(path):
    # Walk from the executable toward the root so the nearest build wins.
    for parent in path.parents:
        match = LLAMA_BUILD.fullmatch(parent.name)
        if match:
            return int(match[1]), parent.name.removeprefix("llama-")
    return None


def tool_versions(source):
    root = None
    names = []
    if source.fixtures is not None:
        root = source.fixtures
        names = source.read_fixture("llama-dirs.out").splitlines()
    elif os.environ.get("UW_LLAMA_ROOT"):
        root = Path(os.environ["UW_LLAMA_ROOT"])
        if root.is_dir():
            names = [child.name for child in root.iterdir() if child.is_dir()]
    builds = [
        (int(match[1]), name)
        for name in names if (match := LLAMA_BUILD.fullmatch(name))
    ]
    newest = max(builds)[1] if builds else None
    running_paths = list(running_llama_paths(source))
    running = sorted({build for path in running_paths if (build := build_root(path)) is not None})
    in_use = [build for _, build in running]
    return {"llama_cpp": {
        "installed_latest": newest.removeprefix("llama-") if newest else None,
        "path": str(root / newest) if newest else None,
        "in_use": in_use[0] if len(in_use) == 1 else None,
        "in_use_builds": in_use,
        "in_use_text": ", ".join(in_use) or ("unknown build" if running_paths else "none running"),
    }}


class PlainText(HTMLParser):
    def __init__(self):
        super().__init__()
        self.parts = []

    def handle_data(self, data):
        self.parts.append(data)

    def handle_starttag(self, tag, attrs):
        if tag in {"br", "p", "div", "li", "pre"}:
            self.parts.append(" ")

    def handle_endtag(self, tag):
        self.handle_starttag(tag, [])


def plain_text(markup):
    parser = PlainText()
    parser.feed(markup)
    parser.close()
    return " ".join("".join(parser.parts).split())


def require_offset(stamp):
    if stamp.utcoffset() is None:
        raise ValueError("timestamp needs a UTC offset")
    return stamp


PACKAGE_NAME = re.compile(r"[a-zA-Z0-9@._+\-]+")


def installed_packages(source):
    if source.fixtures is not None:
        return set(source.read_fixture("installed.out").splitlines())
    return set(checked_output(source, "pacman", "-Qq").splitlines())


def news(source, last="", mode=None):
    try:
        contents = source.read_fixture("news.rss") if source.fixtures is not None else sys.stdin.read()
        cutoff = require_offset(datetime.fromisoformat(last)) if last not in ("", "null") else None
        root = ElementTree.fromstring(contents)
        channel = root.find("channel")
        if root.tag != "rss" or channel is None:
            raise ValueError("expected an RSS channel")
        installed = installed_packages(source) if mode == "--match-installed" else None
        posts = []
        for item in channel.findall("item"):
            published = require_offset(parsedate_to_datetime(item.findtext("pubDate", "")))
            if cutoff is not None and published <= cutoff:
                continue
            title = item.findtext("title", "").strip()
            link = item.findtext("link", "").strip()
            if not title or not link:
                raise ValueError("RSS item is missing a title or link")
            content = item.findtext("{http://purl.org/rss/1.0/modules/content/}encoded")
            if content is None:
                content = item.findtext("description", "")
            text = plain_text(content)
            post = {
                "title": title,
                "link": link,
                "date": published.astimezone(timezone.utc).isoformat(),
                "text": text,
            }
            if installed is not None:
                # Strip prose punctuation before matching complete package tokens.
                tokens = PACKAGE_NAME.findall(f"{title}\n{text}")
                matches = sorted(installed.intersection(token.rstrip(".") for token in tokens))
                if not matches:
                    continue
                post["packages"] = matches
            posts.append(post)
        return posts
    except (ElementTree.ParseError, OSError, ValueError) as error:
        return {"ok": False, "error": f"could not read Arch news: {error}"}


DISPATCH = ("hyprctl", "dispatch", "exec", "--", "xdg-terminal-exec", "-e", "omarchy", "update")


def newest_hyprland_signature(runtime):
    sockets = []
    if runtime:
        for path in (Path(runtime) / "hypr").glob("*/.socket.sock"):
            try:
                info = path.lstat()
            except FileNotFoundError:
                continue  # A Hyprland instance can exit during enumeration.
            if stat.S_ISSOCK(info.st_mode):
                sockets.append((info.st_mtime_ns, path.parent.name))
    return max(sockets)[1] if sockets else None


def open_terminal(source):
    if source.fixtures is not None:
        if (source.fixtures / "no-hyprland").exists():
            raise CheckError("no Hyprland session")
        (source.fixtures / "dispatched").write_text(shlex.join(DISPATCH) + "\n", encoding="utf-8")
        return None
    signature = newest_hyprland_signature(os.environ.get("XDG_RUNTIME_DIR"))
    if signature is None:
        raise CheckError("no Hyprland session (no socket under XDG_RUNTIME_DIR/hypr)")
    result = subprocess.run(
        DISPATCH, encoding="utf-8", capture_output=True, check=False,
        env={**os.environ, "HYPRLAND_INSTANCE_SIGNATURE": signature},
        stdin=subprocess.DEVNULL,
    )
    if result.returncode:
        raise command_error(result)
    if result.stdout.strip() != "ok":
        detail = (result.stderr or result.stdout).strip()
        raise CheckError(f"Hyprland did not confirm the terminal launch: {detail or 'empty reply'}")
    return None


def notify(source, headline):
    if source.fixtures is not None:
        (source.fixtures / "notified").write_text(headline + "\n", encoding="utf-8")
    else:
        checked_output(source, "notify-send", "--", "Update watch", headline)


def run(helper):
    try:
        args = sys.argv[1:]
        if helper is notify:
            if len(args) != 1 or not args[0].strip():
                raise CheckError("requires one notification headline")
        elif helper is news:
            if len(args) > 1 and (len(args) != 2 or args[1] != "--match-installed"):
                raise CheckError("expected a last-upgrade timestamp and optional --match-installed")
        elif helper in (pending_repo, pending_aur):
            if args not in ([], ["--snapshot"]):
                raise CheckError("expected optional --snapshot")
        elif helper is last_upgrade:
            if args not in ([], ["--brief"]):
                raise CheckError("expected optional --brief")
        elif helper is pending_digest:
            if args and (len(args) != 2 or not all(re.fullmatch(r"[0-9a-f]{64}", arg) for arg in args)):
                raise CheckError("expected two SHA-256 package snapshot digests")
        elif args:
            raise CheckError("takes no arguments")
        result = helper(Source(), *args)
        if result is not None:
            print(result if helper is pending_digest else json.dumps(result))
    except (CheckError, OSError, ValueError) as error:
        print(f"{Path(sys.argv[0]).name}: {error}", file=sys.stderr)
        return 1
    return 0
