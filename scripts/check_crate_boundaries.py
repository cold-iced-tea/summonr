#!/usr/bin/env python3
"""Offline deterministic checks for Summonr's Ward DAG purity, manifest hygiene,
and CLI facade invariants, driven by `.scry-wards.toml` (version = 1)."""
import pathlib
import re
import sys
import tomllib

ROOT = pathlib.Path(__file__).resolve().parents[1]
NON_DEV_SECTIONS = ("dependencies", "build-dependencies")
FORBIDDEN_NON_DEV_PACKAGES = ("summonr-test-support",)

ALLOWED_TOP_KEYS = {"version", "policy_files", "ward", "forbidden_pattern"}
ALLOWED_WARD_KEYS = {"crate", "allowed_deps", "forbidden_deps", "reason"}
ALLOWED_PATTERN_KEYS = {"scope", "extensions", "contains", "contains_all", "reason"}


def _norm_rel(raw: str) -> str:
    s = raw.replace("\\", "/").strip()
    while s.startswith("./"):
        s = s[2:]
    return s.rstrip("/")


def _validate_rel_path(raw: str, label: str) -> str:
    if not isinstance(raw, str) or not raw.strip():
        raise AssertionError(f"{label} must be a non-empty string")
    if raw.startswith("/") or raw.startswith("\\"):
        raise AssertionError(f"{label} must be a relative path inside the repo, got `{raw}`")
    norm = _norm_rel(raw)
    if not norm or norm.startswith("/") or any(seg == ".." for seg in norm.split("/")):
        raise AssertionError(f"{label} must be a non-empty relative path inside the repo, got `{raw}`")
    return norm


def _validate_str_list(val, label: str, allow_empty: bool) -> list[str]:
    if not isinstance(val, list):
        raise AssertionError(f"{label} must be a list of strings")
    if not allow_empty and not val:
        raise AssertionError(f"{label} must be a non-empty list of strings")
    out = []
    for idx, item in enumerate(val):
        if not isinstance(item, str) or not item.strip():
            raise AssertionError(f"{label}[{idx}] must be a non-empty string")
        out.append(item)
    return out


def strip_rust_comments(src: str) -> str:
    """Strip Rust `//` line comments and nested `/* ... */` block comments outside
    string/raw-string/char literals, preserving newlines so line numbers stay exact."""
    n = len(src)
    out: list[str] = []
    i = 0
    block_depth = 0

    while i < n:
        ch = src[i]
        nxt = src[i + 1] if i + 1 < n else ""

        if block_depth > 0:
            if ch == "/" and nxt == "*":
                block_depth += 1
                out.append("  ")
                i += 2
            elif ch == "*" and nxt == "/":
                block_depth -= 1
                out.append("  ")
                i += 2
            elif ch == "\n":
                out.append("\n")
                i += 1
            else:
                out.append(" ")
                i += 1
            continue

        # Line comment: // ... \n
        if ch == "/" and nxt == "/":
            out.append("  ")
            i += 2
            while i < n and src[i] != "\n":
                out.append(" ")
                i += 1
            continue

        # Block comment start: /*
        if ch == "/" and nxt == "*":
            block_depth = 1
            out.append("  ")
            i += 2
            continue

        # Raw string literal: r"...", r#"..."#, br"...", br#"..."#, cr"...", cr#"..."#
        # Require i == 0 or a non-identifier preceding char so identifiers ending in
        # r/b/br/c/cr are not misread as string prefixes.
        prev_is_non_ident = i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_")
        if prev_is_non_ident and (ch == "r" or (ch in ("b", "c") and nxt == "r")):
            j = i + (2 if ch in ("b", "c") else 1)
            hashes = 0
            while j < n and src[j] == "#":
                hashes += 1
                j += 1
            if j < n and src[j] == '"':
                out.append(src[i : j + 1])
                i = j + 1
                end_seq = '"' + ("#" * hashes)
                end_idx = src.find(end_seq, i)
                if end_idx == -1:
                    out.append(src[i:])
                    break
                out.append(src[i : end_idx + len(end_seq)])
                i = end_idx + len(end_seq)
                continue

        # Regular string literal: "..."
        if ch == '"':
            out.append(ch)
            i += 1
            while i < n:
                c = src[i]
                out.append(c)
                i += 1
                if c == "\\" and i < n:
                    out.append(src[i])
                    i += 1
                elif c == '"':
                    break
            continue

        # Char literal (avoid confusing Rust lifetimes like `'a` or `'static`):
        if ch == "'":
            if i + 2 < n and src[i + 1] == "\\":
                # Escaped char literal like `'\''` or `'\n'` or `'\x7f'`
                k = i + 2
                while k < n and src[k] not in ("'", "\n"):
                    k += 1
                if k < n and src[k] == "'":
                    out.append(src[i : k + 1])
                    i = k + 1
                    continue
            elif i + 2 < n and src[i + 2] == "'" and src[i + 1] != "\n":
                out.append(src[i : i + 3])
                i += 3
                continue

        out.append(ch)
        i += 1

    return "".join(out)


def collapse_ascii_ws(s: str) -> str:
    return " ".join(s.split())


def normalize_rust_fragment(s: str) -> str:
    """Collapse ASCII whitespace, remove spaces around `::`, normalize root-prefixed
    `use::` to `use `, and collapse brace-glob imports (`::{*}`, `::{..., *}`) to `::*`
    so comment-split, multiline, or brace-glob `use` / `pub use` statements match consistently."""
    collapsed = collapse_ascii_ws(s)
    norm = re.sub(r"\s*::\s*", "::", collapsed)
    norm = re.sub(r"\buse::", "use ", norm)
    norm = re.sub(r"::\{(?:[^{}]*[,\s])?\*(?:[\s,][^{}]*)?\}", "::*", norm)
    return norm


def iter_non_dev_deps(
    manifest: dict,
    *,
    manifest_dir: pathlib.Path | None = None,
    workspace_deps: dict | None = None,
    workspace_root: pathlib.Path | None = None,
):
    """Yield (section_label, dep_key, resolved_package_name, resolved_abs_path) for every
    non-dev dependency table, including `[build-dependencies]`, `[target.*.dependencies]`,
    `[target.*.build-dependencies]`, Cargo `package = "..."` aliases, and `{ workspace = true }`
    inheritance from `[workspace.dependencies]`."""
    ws_deps = workspace_deps or {}
    tables = [("", manifest)]
    for target_cfg, target_table in manifest.get("target", {}).items():
        if isinstance(target_table, dict):
            tables.append((f"target.{target_cfg}.", target_table))
    for prefix, table in tables:
        for section in NON_DEV_SECTIONS:
            deps = table.get(section, {})
            if not isinstance(deps, dict):
                continue
            for name, value in deps.items():
                package = name
                resolved_path: pathlib.Path | None = None
                if isinstance(value, dict):
                    if value.get("workspace") is True:
                        ws_spec = ws_deps.get(name)
                        if isinstance(ws_spec, dict):
                            package = value.get("package") or ws_spec.get("package") or name
                            raw_path = value.get("path")
                            if isinstance(raw_path, str) and manifest_dir is not None:
                                resolved_path = (manifest_dir / raw_path).resolve()
                            elif isinstance(ws_spec.get("path"), str) and workspace_root is not None:
                                resolved_path = (workspace_root / ws_spec["path"]).resolve()
                        else:
                            package = value.get("package") or name
                            raw_path = value.get("path")
                            if isinstance(raw_path, str) and manifest_dir is not None:
                                resolved_path = (manifest_dir / raw_path).resolve()
                    else:
                        package = value.get("package") or name
                        raw_path = value.get("path")
                        if isinstance(raw_path, str) and manifest_dir is not None:
                            resolved_path = (manifest_dir / raw_path).resolve()
                yield f"{prefix}{section}", name, package, resolved_path


def _resolve_workspace_deps(repo_root: pathlib.Path, manifest_path: pathlib.Path, root_ws_deps: dict):
    """Return (workspace_deps, workspace_root) for a manifest, checking an enclosing
    `panels/Cargo.toml` workspace first if applicable."""
    panels_dir = (repo_root / "panels").resolve()
    manifest_resolved = manifest_path.resolve()
    try:
        manifest_resolved.relative_to(panels_dir)
        in_panels = True
    except ValueError:
        in_panels = False

    if in_panels:
        panels_manifest = panels_dir / "Cargo.toml"
        if panels_manifest.is_file():
            pdata = tomllib.loads(panels_manifest.read_text(encoding="utf-8"))
            p_ws_deps = pdata.get("workspace", {}).get("dependencies", {})
            if isinstance(p_ws_deps, dict) and p_ws_deps:
                merged = dict(root_ws_deps)
                merged.update(p_ws_deps)
                return merged, panels_dir
    return root_ws_deps, repo_root.resolve()


def _discover_manifests(repo_root: pathlib.Path) -> list[pathlib.Path]:
    """Discover root Cargo.toml, all workspace members, and all panels/**/Cargo.toml."""
    manifests: set[pathlib.Path] = set()
    root_manifest = repo_root / "Cargo.toml"
    if root_manifest.is_file():
        manifests.add(root_manifest.resolve())
        root_data = tomllib.loads(root_manifest.read_text(encoding="utf-8"))
        ws = root_data.get("workspace", {})
        excludes = set()
        for ex in ws.get("exclude", []) or []:
            if isinstance(ex, str):
                for p in repo_root.glob(ex):
                    excludes.add(p.resolve())
        for member in ws.get("members", []) or []:
            if not isinstance(member, str):
                continue
            if member == ".":
                continue
            for mdir in sorted(repo_root.glob(member)):
                if mdir.resolve() in excludes:
                    continue
                cand = mdir / "Cargo.toml"
                if cand.is_file():
                    manifests.add(cand.resolve())

    # Always scan crates/*/Cargo.toml as a safety net.
    for cand in sorted(repo_root.glob("crates/*/Cargo.toml")):
        if cand.is_file():
            manifests.add(cand.resolve())

    # Always scan all panels/**/Cargo.toml (including panels/Cargo.toml and nested crates).
    panels_dir = repo_root / "panels"
    if panels_dir.is_dir():
        for cand in sorted(panels_dir.rglob("Cargo.toml")):
            if cand.is_file():
                manifests.add(cand.resolve())

    return sorted(manifests)


def check_manifest(
    path: pathlib.Path,
    forbidden_packages=None,
    *,
    workspace_deps: dict | None = None,
    workspace_root: pathlib.Path | None = None,
    dir_to_pkg: dict[pathlib.Path, str] | None = None,
):
    """Check a single Cargo.toml for forbidden non-dev dependencies (Threat 4)."""
    forbidden = set(forbidden_packages or FORBIDDEN_NON_DEV_PACKAGES)
    manifest = tomllib.loads(path.read_text(encoding="utf-8"))
    own_name = manifest.get("package", {}).get("name")
    dir_map = dir_to_pkg or {}
    for section, name, package, resolved_path in iter_non_dev_deps(
        manifest,
        manifest_dir=path.parent.resolve(),
        workspace_deps=workspace_deps,
        workspace_root=workspace_root,
    ):
        effective_pkg = package
        if resolved_path is not None and resolved_path in dir_map:
            effective_pkg = dir_map[resolved_path]
        elif resolved_path is not None and (resolved_path / "Cargo.toml").is_file():
            try:
                target_data = tomllib.loads((resolved_path / "Cargo.toml").read_text(encoding="utf-8"))
                target_pkg = target_data.get("package", {}).get("name")
                if isinstance(target_pkg, str) and target_pkg:
                    effective_pkg = target_pkg
            except (OSError, tomllib.TOMLDecodeError):
                pass
        if (package in forbidden or effective_pkg in forbidden) and effective_pkg != own_name:
            bad_pkg = effective_pkg if effective_pkg in forbidden else package
            raise AssertionError(
                f"forbidden non-dev dependency `{bad_pkg}` (alias `{name}`) in "
                f"[{section}] of {path}"
            )


def load_wards(repo_root: pathlib.Path, wards_path: pathlib.Path | None = None) -> dict:
    """Strictly parse and validate `.scry-wards.toml` (version = 1, rejecting unknown keys)."""
    target = wards_path if wards_path is not None else (repo_root / ".scry-wards.toml")
    if not target.is_file():
        raise AssertionError(f"missing declarative ward policy: {target}")
    policy = tomllib.loads(target.read_text(encoding="utf-8"))

    unknown_top = set(policy.keys()) - ALLOWED_TOP_KEYS
    if unknown_top:
        raise AssertionError(
            f"unknown top-level key(s) in {target}: {sorted(unknown_top)}"
        )

    version = policy.get("version")
    if version != 1 or isinstance(version, bool):
        raise AssertionError(f"unsupported .scry-wards.toml version: {version!r}")

    if "policy_files" in policy:
        pf_list = _validate_str_list(policy["policy_files"], "policy_files", allow_empty=True)
        for idx, raw in enumerate(pf_list):
            _validate_rel_path(raw, f"policy_files[{idx}]")

    if "ward" in policy:
        wards = policy["ward"]
        if not isinstance(wards, list):
            raise AssertionError("`ward` must be an array of tables (`[[ward]]`)")
        for idx, ward in enumerate(wards):
            if not isinstance(ward, dict):
                raise AssertionError(f"`ward[{idx}]` must be a table")
            unknown_w = set(ward.keys()) - ALLOWED_WARD_KEYS
            if unknown_w:
                raise AssertionError(
                    f"unknown key(s) in `ward[{idx}]`: {sorted(unknown_w)}"
                )
            crate_raw = ward.get("crate")
            if not isinstance(crate_raw, str) or not _norm_rel(crate_raw):
                raise AssertionError(f"`ward[{idx}].crate` must be a non-empty string")
            has_allowed = "allowed_deps" in ward
            if has_allowed:
                _validate_str_list(
                    ward["allowed_deps"], f"ward[{idx}].allowed_deps", allow_empty=True
                )
            forbidden_deps = []
            if "forbidden_deps" in ward:
                forbidden_deps = _validate_str_list(
                    ward["forbidden_deps"], f"ward[{idx}].forbidden_deps", allow_empty=True
                )
            if not has_allowed and not forbidden_deps:
                raise AssertionError(
                    f"`ward[{idx}]` for `{crate_raw}` must specify `allowed_deps` and/or non-empty `forbidden_deps`"
                )
            if "reason" in ward and not isinstance(ward["reason"], str):
                raise AssertionError(f"`ward[{idx}].reason` must be a string")

    if "forbidden_pattern" in policy:
        rules = policy["forbidden_pattern"]
        if not isinstance(rules, list):
            raise AssertionError("`forbidden_pattern` must be an array of tables")
        for idx, rule in enumerate(rules):
            if not isinstance(rule, dict):
                raise AssertionError(f"`forbidden_pattern[{idx}]` must be a table")
            unknown_p = set(rule.keys()) - ALLOWED_PATTERN_KEYS
            if unknown_p:
                raise AssertionError(
                    f"unknown key(s) in `forbidden_pattern[{idx}]`: {sorted(unknown_p)}"
                )
            _validate_rel_path(rule.get("scope"), f"forbidden_pattern[{idx}].scope")
            if "extensions" in rule:
                exts = _validate_str_list(
                    rule["extensions"], f"forbidden_pattern[{idx}].extensions", allow_empty=False
                )
                for eidx, e in enumerate(exts):
                    if not e.lstrip("."):
                        raise AssertionError(
                            f"`forbidden_pattern[{idx}].extensions[{eidx}]` must not be empty"
                        )
            contains = rule.get("contains")
            if contains is not None and (not isinstance(contains, str) or not contains):
                raise AssertionError(f"`forbidden_pattern[{idx}].contains` must be a non-empty string")
            contains_all = []
            if "contains_all" in rule:
                contains_all = _validate_str_list(
                    rule["contains_all"], f"forbidden_pattern[{idx}].contains_all", allow_empty=False
                )
            if contains is None and not contains_all:
                raise AssertionError(
                    f"`forbidden_pattern[{idx}]` must specify `contains` and/or non-empty `contains_all`"
                )
            if "reason" in rule and not isinstance(rule["reason"], str):
                raise AssertionError(f"`forbidden_pattern[{idx}].reason` must be a string")

    return policy


def _iter_pattern_files(repo_root: pathlib.Path, scope: str, extensions):
    target = repo_root / scope
    if target.is_file():
        yield target
        return
    if not target.is_dir():
        raise AssertionError(f"forbidden_pattern scope missing: {target}")
    ext_list = extensions if extensions is not None else ["rs"]
    ext_set = {f".{e.lstrip('.')}" for e in ext_list}
    for path in sorted(target.rglob("*")):
        if not path.is_file():
            continue
        if ext_set and path.suffix not in ext_set:
            continue
        yield path


def _fragment_matches(norm_fragment: str, contains: str | None, contains_all: list[str]) -> bool:
    if contains is not None:
        nc = normalize_rust_fragment(contains)
        if nc not in norm_fragment:
            return False
    if contains_all:
        cursor = 0
        for tok in contains_all:
            nt = normalize_rust_fragment(tok)
            pos = norm_fragment.find(nt, cursor)
            if pos == -1:
                return False
            cursor = pos + len(nt)
    return True


def _iter_statements_with_lines(stripped_src: str):
    """Yield (start_lineno, statement_text) for each `;`-delimited statement."""
    lineno = 1
    stmt_start = 1
    buf: list[str] = []
    for ch in stripped_src:
        if not buf and not ch.isspace():
            stmt_start = lineno
        if ch == "\n":
            lineno += 1
        if ch == ";":
            text = "".join(buf).strip()
            if text:
                yield stmt_start, text
            buf = []
        else:
            buf.append(ch)
    tail = "".join(buf).strip()
    if tail:
        yield stmt_start, tail


def check_wards(repo_root: pathlib.Path, wards_path: pathlib.Path | None = None):
    """Validate all rules declared in `.scry-wards.toml` against `repo_root`."""
    repo_root = repo_root.resolve()
    policy = load_wards(repo_root, wards_path=wards_path)
    manifests = _discover_manifests(repo_root)

    root_manifest = repo_root / "Cargo.toml"
    root_ws_deps: dict = {}
    if root_manifest.is_file():
        root_data = tomllib.loads(root_manifest.read_text(encoding="utf-8"))
        ws_deps_raw = root_data.get("workspace", {}).get("dependencies", {})
        if isinstance(ws_deps_raw, dict):
            root_ws_deps = ws_deps_raw

    workspace_packages: dict[str, str] = {}
    dir_to_pkg: dict[pathlib.Path, str] = {}
    parsed: dict[pathlib.Path, dict] = {}
    for path in manifests:
        data = tomllib.loads(path.read_text(encoding="utf-8"))
        parsed[path] = data
        pkg_name = data.get("package", {}).get("name")
        if pkg_name:
            rel_dir = path.parent.relative_to(repo_root).as_posix()
            workspace_packages[pkg_name] = rel_dir
            dir_to_pkg[path.parent.resolve()] = pkg_name

    for path in manifests:
        ws_deps, ws_root = _resolve_workspace_deps(repo_root, path, root_ws_deps)
        check_manifest(
            path,
            workspace_deps=ws_deps,
            workspace_root=ws_root,
            dir_to_pkg=dir_to_pkg,
        )

    # Ward DAG purity: enforce both `allowed_deps` and `forbidden_deps`.
    for ward in policy.get("ward", []):
        crate_rel = _norm_rel(ward["crate"])
        has_allowed = "allowed_deps" in ward
        allowed_entries = {_norm_rel(x) for x in ward.get("allowed_deps", [])}
        allowed_pkgs = {
            pkg
            for pkg, rel in workspace_packages.items()
            if rel in allowed_entries or pkg in allowed_entries
        }
        forbidden_entries = {_norm_rel(x) for x in ward.get("forbidden_deps", [])}
        forbidden_pkgs = set(forbidden_entries) | {
            pkg
            for pkg, rel in workspace_packages.items()
            if rel in forbidden_entries or pkg in forbidden_entries
        }

        manifest_path = (repo_root / crate_rel / "Cargo.toml").resolve()
        if not manifest_path.is_file():
            # Allow referencing by package name as well as relative dir.
            matched_rel = workspace_packages.get(crate_rel)
            if matched_rel:
                manifest_path = (repo_root / matched_rel / "Cargo.toml").resolve()
        if not manifest_path.is_file():
            raise AssertionError(f"ward crate manifest not found: {manifest_path}")
        data = parsed.get(manifest_path) or tomllib.loads(
            manifest_path.read_text(encoding="utf-8")
        )
        ws_deps, ws_root = _resolve_workspace_deps(repo_root, manifest_path, root_ws_deps)
        for section, name, package, resolved_path in iter_non_dev_deps(
            data,
            manifest_dir=manifest_path.parent.resolve(),
            workspace_deps=ws_deps,
            workspace_root=ws_root,
        ):
            effective_pkg = package
            if resolved_path is not None and resolved_path in dir_to_pkg:
                effective_pkg = dir_to_pkg[resolved_path]

            if effective_pkg in forbidden_pkgs or package in forbidden_pkgs:
                raise AssertionError(
                    f"ward forbidden_deps violation in {crate_rel}: non-dev [{section}] "
                    f"depends on forbidden crate `{effective_pkg}` (alias `{name}`); "
                    f"forbidden: {sorted(forbidden_entries)}"
                )
            if has_allowed and effective_pkg in workspace_packages and effective_pkg not in allowed_pkgs:
                raise AssertionError(
                    f"ward DAG violation in {crate_rel}: non-dev [{section}] "
                    f"depends on forbidden workspace crate `{effective_pkg}` (alias `{name}`); "
                    f"allowed: {sorted(allowed_entries)}"
                )

    # Facade & glob re-export hygiene patterns (`[[forbidden_pattern]]`).
    for rule in policy.get("forbidden_pattern", []):
        scope = _norm_rel(rule["scope"])
        extensions = rule.get("extensions")
        contains = rule.get("contains")
        contains_all = rule.get("contains_all") or []
        reason = rule.get("reason", scope)
        for target in _iter_pattern_files(repo_root, scope, extensions):
            raw_src = target.read_text(encoding="utf-8")
            stripped = strip_rust_comments(raw_src) if target.suffix == ".rs" else raw_src
            rel_target = target.relative_to(repo_root)

            # 1. Line-by-line check (aligned with scry).
            for lineno, line in enumerate(stripped.splitlines(), 1):
                norm = normalize_rust_fragment(line)
                if not norm:
                    continue
                if _fragment_matches(norm, contains, contains_all):
                    label = contains if contains is not None else str(contains_all)
                    raise AssertionError(
                        f"forbidden pattern `{label}` in {rel_target}:{lineno}: {reason}"
                    )

            # 2. Statement-level check (catches multiline / comment-split `use` / `pub use`).
            if target.suffix == ".rs":
                for start_line, stmt in _iter_statements_with_lines(stripped):
                    norm_stmt = normalize_rust_fragment(stmt)
                    if not norm_stmt:
                        continue
                    if _fragment_matches(norm_stmt, contains, contains_all):
                        label = contains if contains is not None else str(contains_all)
                        raise AssertionError(
                            f"forbidden multiline/statement pattern `{label}` in "
                            f"{rel_target}:{start_line}: {reason}"
                        )


def check_repo(repo_root: pathlib.Path = ROOT, wards_path: pathlib.Path | None = None):
    check_wards(repo_root, wards_path=wards_path)
    # Preserve existing CLI facade assertions from check_crate_boundaries.py,
    # using comment-stripped normalized statements so comments/newlines cannot bypass them.
    main_raw = (repo_root / "src/main.rs").read_text(encoding="utf-8")
    main_stripped = strip_rust_comments(main_raw).split("mod cli;")[0]
    main_norm = normalize_rust_fragment(main_stripped)
    assert "summonr_core::*" not in main_norm, "src/main.rs must not glob-import summonr_core::*"
    assert "summonr_ritual::ritual" in main_norm, "src/main.rs must import summonr_ritual::ritual"
    assert "store," not in main_norm, "src/main.rs must not import summonr_core::store"
    for module in ("keys", "ritual", "util"):
        facade_raw = (repo_root / f"crates/summonr-core/src/{module}.rs").read_text(encoding="utf-8")
        facade_stripped = strip_rust_comments(facade_raw)
        for start_line, stmt in _iter_statements_with_lines(facade_stripped):
            norm_stmt = normalize_rust_fragment(stmt)
            assert not (
                norm_stmt.startswith("pub use summonr_") and "::*" in norm_stmt
            ), f"glob pub re-export in crates/summonr-core/src/{module}.rs:{start_line}"


if __name__ == "__main__":
    target_root = pathlib.Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else ROOT
    wards_override = pathlib.Path(sys.argv[2]).resolve() if len(sys.argv) > 2 else None
    check_repo(target_root, wards_path=wards_override)
    print("PASS: ward DAG purity, non-dev manifest checks, and CLI facade boundaries")
