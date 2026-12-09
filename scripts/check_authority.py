#!/usr/bin/env python3
"""CI check enforcing that authority decisions go only through `Core::authorize`
(`src/core/principal.rs`), outside an explicit, count-checked
`(path, function, pattern, count, reason)` allowlist.

Usage: `python3 -B scripts/check_authority.py [--self-test]`.
"""
from collections import Counter
from pathlib import Path
import sys

sys.dont_write_bytecode = True
ROOT = Path(__file__).resolve().parents[1]
ROLES = {"admin", "auditor", "author", "policy_author", "agent_runner", "security_admin", "reviewer", "summoner"}
FAMILIAR_METHODS = {"contains", "iter", "into_iter", "binary_search", "as_slice"}
LOW_LEVEL_DECISION_CALLS = {
    "org_scope_allows", "org_chain_live", "org_chain_live_in",
    "authorize_model", "authorize_reagent", "authorize_reagent_in_ritual",
}

# (path, function, pattern, count, reason)
ALLOWLIST = [
    ("src/core/rbac.rs", "authorize_reagent_in_ritual", "org_allows", 3, "decision-path helper called by Core::authorize via authorize_reagent"),
    ("src/core/org_tests.rs", "expired_parent_charter_refuses_child", "org_allows", 2, "unit test of Core::org_allows charter expiry"),
    ("src/core/org_tests.rs", "org_state_read_error_fails_closed", "org_allows", 1, "unit test of Core::org_allows fail-closed on DB error"),
    ("src/core/org.rs", "org_chain_live", "org_chain_live_in", 1, "org decision helper: Core::org_chain_live delegates to org_chain_live_in under DB lock"),
    ("src/core/org.rs", "org_allows_in", "org_chain_live_in", 1, "org decision helper: Core::org_allows_in resolves live charter chain before org_scope_allows"),
    ("src/core/org.rs", "org_allows_in", "org_scope_allows", 1, "org decision helper: Core::org_allows_in checks OrgPerm against resolved charter chain"),
    ("src/core/signed.rs", "dispatch_as", "org_chain_live", 1, "post-denial audit detail: distinguish broken charter chain from out-of-scope ritual after Core::authorize denies"),
    ("src/core/org_tests.rs", "role_bindings_grant_nothing_when_active", "authorize_reagent", 1, "unit test of Core::authorize_reagent ignoring RBAC bindings in active org mode"),
    ("src/core/org_tests.rs", "org_state_read_error_fails_closed", "authorize_reagent", 1, "unit test of Core::authorize_reagent fail-closed on org_state DB error"),
    ("src/core/principal/mod.rs", "core_owner_uid", "geteuid", 1, "socket peer-UID binding: core.sock owner UID comparison"),
    ("src/core/agent_socket.rs", "owner_uid", "geteuid", 1, "socket peer-UID binding: prevent mapping owner UID onto agent.sock"),
    ("src/cli/possess.rs", "current_username", "geteuid", 1, "CLI helper: resolve invoking OS username for summonr possess"),
    ("src/cli/possess.rs", "is_alive_owned_by", "geteuid", 1, "CLI helper: process-group UID check for possessed child cleanup"),
    ("src/cli/possess_check.rs", "owner_uid", "geteuid", 1, "CLI helper: possess --check diagnostic probe of current OS UID"),
    ("src/cli/presence.rs", "reset_cmd", "geteuid", 1, "CLI helper: root-UID check before unlinking /etc/summonr/presence-policy"),
    ("src/cli/presence.rs", "write_policy_cmd", "geteuid", 1, "CLI helper: root-UID check before writing /etc/summonr/presence-policy"),
    ("src/presence.rs", "policy_file_rejects_non_root_group_writable_and_symlinks", "geteuid", 1, "unit test: skip non-root policy rejection assertion when running as root"),
    ("src/core/attune.rs", "attune_model", "current_actor", 1, "audit attribution: summon.start event actor field"),
    ("src/core/audit.rs", "audit_mutation", "current_actor", 1, "audit attribution: append_audit_tx actor"),
    ("src/core/audit.rs", "record_audit", "current_actor", 1, "audit attribution: record_audit_as actor"),
    ("src/core/dataset.rs", "dataset_export", "current_actor", 1, "audit attribution: dataset.export audit_log actor"),
    ("src/core/pacts/lifecycle.rs", "pact_agree", "current_actor", 1, "audit attribution: apply_pact_agreement audit_log actor"),
    ("src/core/pacts/lifecycle.rs", "caller_append", "current_actor", 1, "audit attribution: pact_outbox actor saved for confirm_own audit_log"),
    ("src/core/pools.rs", "pool_kill", "current_actor", 1, "audit attribution: pool_kills.killed_by and audit_log actor"),
    ("src/core/possessions.rs", "possession_start", "current_actor", 1, "audit attribution: possession.start audit_log actor"),
    ("src/core/possessions.rs", "possession_end", "current_actor", 1, "audit attribution: possession.end audit_log actor"),
    ("src/core/principal/authorize.rs", "authorize_rpc", "current_actor", 1, "audit attribution: org.denied / rbac.denied actor for revoked operator"),
    ("src/core/proposals.rs", "propose_ritual_as", "current_actor", 1, "sets ritual_proposals.caller replay namespace and submitter/proposal.submit audit attribution"),
    ("src/core/proposals.rs", "proposal_decide_inner", "current_actor", 1, "audit attribution: proposal.accept / proposal.reject audit_log actor"),
    ("src/core/rbac.rs", "rbac_sync_operator_role", "current_actor", 1, "audit attribution: rbac_actor_roles.granted_by"),
    ("src/core/rbac.rs", "rbac_actor_bind", "current_actor", 1, "audit attribution: rbac_actor_roles.granted_by"),
    ("src/core/resolve.rs", "make_run", "current_actor", 1, "records summons.familiar for audit/pool caller attribution and feeds owner_of for N14 separation-of-duties (phase 2)"),
    ("src/core/storage.rs", "finish_summon_with_tools", "current_actor", 1, "audit attribution: pool.watermark and summon.end audit_log actor"),
    ("src/core.rs", "revive", "current_actor", 1, "audit attribution: propagate ActorGuard across spawned run thread"),
    ("src/core.rs", "recast", "current_actor", 1, "audit attribution: propagate ActorGuard across spawned run thread"),
    ("src/core.rs", "invoke_spec", "current_actor", 1, "audit attribution: propagate ActorGuard across spawned run thread"),
    ("src/core/server.rs", "handle_unsigned_request", "current_actor", 1, "audit attribution: propagate ActorGuard into cancel-on-drop tether thread"),
    ("src/core/petitions.rs", "petition_decide_as", "current_actor", 1, "audit attribution: decided_by field on petition decision"),
    ("src/cli/work.rs", "job_command", "familiar_allowed", 1, "CLI flag validation: local allowed option-names slice, not familiars.allowed"),
    ("src/core/agent_socket.rs", "handle_agent_request_as_uid", "familiar_allowed", 1, "socket peer-UID binding: check familiar liveness before binding PrincipalGuard"),
    ("src/core/familiars.rs", "familiar_register_grant", "familiar_allowed", 2, "familiar store mutation: deduplicate initial allowed list on registration"),
    ("src/core/familiars.rs", "familiar_allow", "familiar_allowed", 1, "familiar store mutation: load/update familiars.allowed on allow/disallow"),
    ("src/core.rs", "record_run_principals", "familiar_allowed", 1, "schema migration 16: backfill pinned child rituals into familiars.allowed"),
    ("src/core/audit.rs", "familiar_allow_and_disallow_roll_back_on_audit_or_state_failure", "familiar_allowed", 6, "unit test: verify atomic rollback of familiars.allowed on audit failure"),
    ("src/core/audit.rs", "audit_export", "host_write", 1, "ruling 51, host writes, phase 2"),
    ("src/core/dataset.rs", "dataset_export", "host_write", 1, "ruling 51, host writes, phase 2"),
    ("src/core/reliquary.rs", "reliquary_export", "host_write", 1, "ruling 51, host writes, phase 2"),
    ("src/core/pacts/export.rs", "pact_export", "host_write", 1, "ruling 51, host writes, phase 2"),
    ("src/core/org.rs", "org_init", "host_write", 1, "core config/root.pub pin creation"),
]


def _scan_quoted(text, j, line):
    buf, n = [], len(text)
    while j < n and text[j] != '"':
        step = 2 if (text[j] == "\\" and j + 1 < n) else 1
        line += text[j:j + step].count("\n")
        buf.append(text[j + step - 1])
        j += step
    return "".join(buf), j + 1, line


def _ident_end(text, k):
    n = len(text)
    while k < n and (text[k].isalnum() or text[k] == "_"):
        k += 1
    return k


def tokenize_rust(text):
    """Tokenize Rust source into (kind, value, line), stripping line and nested block comments."""
    tokens, i, n, line = [], 0, len(text), 1
    while i < n:
        ch = text[i]
        if ch in " \t\r\n":
            line += ch == "\n"
            i += 1
        elif text.startswith("//", i):
            nl = text.find("\n", i + 2)
            i = n if nl == -1 else nl
        elif text.startswith("/*", i):
            depth, i = 1, i + 2
            while i < n and depth > 0:
                if text.startswith(("/*", "*/"), i):
                    depth += 1 if text[i] == "/" else -1
                    i += 2
                else:
                    line += text[i] == "\n"
                    i += 1
        elif ch in ("r", "b", "c"):
            plen = 2 if text[i:i + 2] in ("br", "cr") else (1 if ch == "r" else 0)
            if plen:
                j = i + plen
                while j < n and text[j] == "#":
                    j += 1
                hashes = j - (i + plen)
                if j < n and text[j] == '"':
                    end_delim = '"' + "#" * hashes
                    end = text.find(end_delim, j + 1)
                    raw = text[j + 1:] if end == -1 else text[j + 1:end]
                    tokens.append(("STR", raw, line))
                    line += raw.count("\n")
                    i = n if end == -1 else end + len(end_delim)
                    continue
                if ch == "r" and hashes == 1 and j < n and (text[j].isalpha() or text[j] == "_"):
                    k = _ident_end(text, j + 1)
                    tokens.append(("IDENT", text[j:k], line))
                    i = k
                    continue
            if ch in ("b", "c") and i + 1 < n and text[i + 1] == '"':
                val, i, end_line = _scan_quoted(text, i + 2, line)
                tokens.append(("STR", val, line))
                line = end_line
            elif text.startswith("b'", i):
                j = i + 2 + (2 if i + 2 < n and text[i + 2] == "\\" else 1)
                while j < n and text[j] not in ("'", "\n"):
                    j += 1
                tokens.append(("STR", "", line))
                i = j + (j < n and text[j] == "'")
            else:
                k = _ident_end(text, i + 1)
                tokens.append(("IDENT", text[i:k], line))
                i = k
        elif ch == '"':
            val, i, end_line = _scan_quoted(text, i + 1, line)
            tokens.append(("STR", val, line))
            line = end_line
        elif ch == "'":
            if i + 1 < n and text[i + 1] == "\\":
                j = i + 2
                if text[j:j + 2] == "u{":
                    while j < n and text[j] not in ("}", "\n"):
                        j += 1
                    j += 1
                else:
                    j += 3 if (j < n and text[j] == "x") else 1
                if j < n and text[j] == "'":
                    tokens.append(("STR", "", line))
                    i = j + 1
                    continue
            if i + 2 < n and text[i + 1] not in ("'", "\\", "\n") and text[i + 2] == "'":
                tokens.append(("STR", text[i + 1], line))
                i += 3
            elif i + 1 < n and (text[i + 1].isalpha() or text[i + 1] == "_"):
                i = _ident_end(text, i + 2)
            else:
                tokens.append(("PUNCT", ch, line))
                i += 1
        elif ch.isalnum() or ch == "_":
            k = _ident_end(text, i + 1)
            tokens.append(("NUM" if ch.isdigit() else "IDENT", text[i:k], line))
            i = k
        else:
            tokens.append(("PUNCT", ch, line))
            i += 1
    return tokens


def is_role_suffix(s):
    if any(s.endswith(f"({r})") for r in ROLES):
        return True
    inner = s[1:-1] if len(s) >= 4 and s[0] == "(" and s[-1] == ")" else ""
    return bool(inner) and inner[0].isalpha() and inner.replace("_", "").isalpha() and inner.islower()


def scan_source(rel, text):
    """Return list of (path, function, pattern, line) hits in `text`."""
    toks = tokenize_rust(text)
    m = len(toks)
    is_test_file = rel.endswith("_tests.rs") or rel.endswith("/tests.rs") or rel.endswith("/test_home.rs")
    brace = paren = bracket = 0
    fn_stack, test_depths, hits = [], [], []
    pending_fn = cfg_test_pending = None
    tok = lambda idx: toks[idx] if 0 <= idx < m else ("", "", 0)
    seq = lambda idx: [tok(idx + k)[:2] for k in range(7)]

    for idx, (kind, val, line) in enumerate(toks):
        window = seq(idx)
        if window[:2] == [("PUNCT", "#"), ("PUNCT", "[")] and cfg_test_pending is None:
            if window[2:4] == [("IDENT", "test"), ("PUNCT", "]")] or window[2:7] == [
                ("IDENT", "cfg"), ("PUNCT", "("), ("IDENT", "test"), ("PUNCT", ")"), ("PUNCT", "]")
            ]:
                cfg_test_pending = brace
        if (kind, val) == ("IDENT", "fn") and paren == bracket == 0 and tok(idx + 1)[0] == "IDENT":
            pending_fn = (tok(idx + 1)[1], brace)

        if kind == "PUNCT":
            if val in "([":
                paren += val == "("
                bracket += val == "["
            elif val in ")]":
                paren -= val == ")" and paren > 0
                bracket -= val == "]" and bracket > 0
            elif val == ";" and paren == bracket == 0:
                if pending_fn and pending_fn[1] == brace:
                    pending_fn = None
                if cfg_test_pending == brace:
                    cfg_test_pending = None
            elif val == "{":
                top = paren == bracket == 0
                brace += 1
                if top and cfg_test_pending == brace - 1:
                    test_depths.append(brace)
                    cfg_test_pending = None
                if top and pending_fn and pending_fn[1] == brace - 1:
                    fn_stack.append((pending_fn[0], brace))
                    pending_fn = None
            elif val == "}":
                if fn_stack and fn_stack[-1][1] == brace:
                    fn_stack.pop()
                if test_depths and test_depths[-1] == brace:
                    test_depths.pop()
                brace -= brace > 0
            continue

        if kind != "IDENT":
            continue
        cur_fn = fn_stack[-1][0] if fn_stack else "<module>"
        in_test, in_principal = is_test_file or bool(test_depths), (rel == "src/core/principal.rs" or rel.startswith("src/core/principal/"))
        in_decision_core = in_principal or rel == "src/core/rbac.rs"
        prev, nxt = tok(idx - 1)[:2], window[1]

        if val == "org_allows" and nxt == ("PUNCT", "(") and prev != ("IDENT", "fn") and not in_principal:
            hits.append((rel, cur_fn, "org_allows", line))
        elif val in LOW_LEVEL_DECISION_CALLS and nxt == ("PUNCT", "(") and prev != ("IDENT", "fn") and not in_decision_core:
            hits.append((rel, cur_fn, val, line))
        elif val in ("ends_with", "contains", "strip_suffix") and prev == ("PUNCT", ".") and nxt == ("PUNCT", "("):
            if tok(idx + 2)[0] == "STR" and is_role_suffix(tok(idx + 2)[1]):
                hits.append((rel, cur_fn, "role_suffix", line))
        elif val == "current_actor" and prev != ("IDENT", "fn"):
            hits.append((rel, cur_fn, "current_actor", line))
        elif val == "geteuid" and nxt == ("PUNCT", "(") and prev != ("IDENT", "fn"):
            hits.append((rel, cur_fn, "geteuid", line))
        elif val == "check_model_authority":
            hits.append((rel, cur_fn, "check_model_authority", line))
        elif not in_principal and (
            (val == "allowed" and nxt == ("PUNCT", ".") and window[2][0] == "IDENT" and window[2][1] in FAMILIAR_METHODS)
            or (val == "allowed" and prev == ("PUNCT", ".") and not in_test)
            or (val in ("familiar_allowed_by_name", "allowed_of") and nxt == ("PUNCT", "(") and prev != ("IDENT", "fn"))
        ):
            hits.append((rel, cur_fn, "familiar_allowed", line))
        elif not in_test and not in_principal and rel.startswith("src/core/") and (
            (val == "operator_role_by_name" and nxt == ("PUNCT", "(") and prev != ("IDENT", "fn"))
            or window[:5] in (
                [("IDENT", "fs"), ("PUNCT", ":"), ("PUNCT", ":"), ("IDENT", "write"), ("PUNCT", "(")],
                [("IDENT", "OpenOptions"), ("PUNCT", ":"), ("PUNCT", ":"), ("IDENT", "new"), ("PUNCT", "(")],
                [("IDENT", "File"), ("PUNCT", ":"), ("PUNCT", ":"), ("IDENT", "create"), ("PUNCT", "(")],
                [("IDENT", "File"), ("PUNCT", ":"), ("PUNCT", ":"), ("IDENT", "create_new"), ("PUNCT", "(")],
            )
        ):
            hits.append((rel, cur_fn, "host_write", line))
    return hits


def evaluate(sources, allowlist):
    allowed, errors, counts, violations = {}, [], Counter(), []
    for path, fn, pat, count, reason in allowlist:
        if not reason or not reason.strip():
            errors.append(f"empty reason: ({path}, {fn}, {pat})")
        if not isinstance(count, int) or count <= 0:
            errors.append(f"invalid count {count!r}: ({path}, {fn}, {pat})")
        if (path, fn, pat) in allowed:
            errors.append(f"duplicate allowlist entry: {(path, fn, pat)}")
        allowed[(path, fn, pat)] = (count, reason)
    for rel, text in sources:
        for path, fn, pat, line in scan_source(rel, text):
            key = (path, fn, pat)
            counts[key] += 1
            if key not in allowed or counts[key] > allowed[key][0]:
                violations.append((path, fn, pat, line))
    stale = [
        (path, fn, pat, counts[(path, fn, pat)], count, reason)
        for path, fn, pat, count, reason in allowlist
        if counts[(path, fn, pat)] < count
    ]
    return violations, stale, errors


def main():
    if sys.argv[1:] == ["--self-test"]:
        return run_self_test()
    if sys.argv[1:]:
        print(f"usage: {sys.argv[0]} [--self-test]", file=sys.stderr)
        sys.exit(2)
    files = sorted((ROOT / "src").rglob("*.rs"))
    sources = [(p.relative_to(ROOT).as_posix(), p.read_text(encoding="utf-8")) for p in files]
    violations, stale, errors = evaluate(sources, ALLOWLIST)
    if errors or violations or stale:
        for msg in errors:
            print(f"FAIL allowlist: {msg}", file=sys.stderr)
        for path, fn, pat, line in violations:
            print(f"FAIL {path}:{line} in `{fn}`: banned `{pat}` outside Core::authorize", file=sys.stderr)
        for path, fn, pat, got, exp, reason in stale:
            print(f"FAIL stale allowlist entry: ({path!r}, {fn!r}, {pat!r}) expected {exp}, found {got} [{reason}]", file=sys.stderr)
        sys.exit(1)
    findings = sum(1 for *_, reason in ALLOWLIST if reason.startswith("FINDING:"))
    print(f"PASS: scanned {len(sources)} Rust files; {len(ALLOWLIST)} allowlist entries verified ({findings} findings)")


# --- Built-in self-test fixtures ---

SELF_TEST_BANNED = [
    ("org_allows", "src/core/h.rs", "impl Core { fn handle(&self) { let _ = self.org_allows(p, perm); } }"),
    ("org_scope_allows", "src/core/h.rs", "impl Core { fn handle(&self) { let _ = Self::org_scope_allows(c, perm); } }"),
    ("org_chain_live", "src/core/h.rs", "impl Core { fn handle(&self) { let _ = self.org_chain_live(p); } }"),
    ("org_chain_live_in", "src/core/h.rs", "impl Core { fn handle(&self) { let _ = Self::org_chain_live_in(db, p); } }"),
    ("authorize_model", "src/core/h.rs", "impl Core { fn handle(&self) { let _ = self.authorize_model(ctx, r, m); } }"),
    ("authorize_reagent", "src/core/h.rs", "impl Core { fn handle(&self) { let _ = self.authorize_reagent(ctx, op, a); } }"),
    ("authorize_reagent_in_ritual", "src/core/h.rs", "impl Core { fn handle(&self) { let _ = self.authorize_reagent_in_ritual(c, r, o, e, g, a); } }"),
    ("role_suffix", "src/core/h.rs", 'fn handle(actor: &str) -> bool { actor.ends_with("(admin)") }'),
    ("role_suffix", "src/core/h.rs", 'fn handle(actor: &str) -> bool { actor.contains("(security_admin)") }'),
    ("current_actor", "src/core/h.rs", "fn handle() { let _ = audit::current_actor(); }"),
    ("current_actor", "src/core/h.rs", "fn handle(x: Option<String>) { let _ = x.unwrap_or_else(audit::current_actor); }"),
    ("geteuid", "src/core/h.rs", "fn handle() -> u32 { unsafe { libc::geteuid() } }"),
    ("familiar_allowed", "src/core/h.rs", "fn handle(allowed: &[String], r: &String) -> bool { allowed.contains(r) }"),
    ("familiar_allowed", "src/core/h.rs", "fn handle(f: &Fam) -> usize { f.allowed.len() }"),
    ("familiar_allowed", "src/core/h.rs", "impl Core { fn handle(&self) { let _ = self.familiar_allowed_by_name(n); } }"),
    ("check_model_authority", "src/core/h.rs", "impl Core { fn handle(&self) { self.check_model_authority(m); } }"),
    ("host_write", "src/core/h.rs", "impl Core { fn handle(&self) { let _ = self.operator_role_by_name(n); } }"),
    ("host_write", "src/core/h.rs", 'fn handle(p: &str) { let _ = std::fs::write(p, b"x"); }'),
]

SELF_TEST_SAFE = """
// self.org_allows(p, perm); Self::org_scope_allows(c, p); self.authorize_model(c, r, m); actor.ends_with("(admin)");
/* nested /* libc::geteuid(); self.org_chain_live(p); fam.allowed.contains(&x); check_model_authority(); */ std::fs::write(p, x); */
fn handle<'a>(org_allows_cache: &'a str) -> &'a str {
    let _s1 = "self.org_allows(p, perm) self.authorize_reagent(c, o, a) actor.ends_with(\\"(admin)\\") current_actor()";
    let _s2 = r#"Self::org_chain_live_in(db, p) self.authorize_reagent_in_ritual(c) fam.allowed.contains(&r) check_model_authority()"#;
    let _s3 = b"audit::current_actor() libc::geteuid()";
    let _ch = '\\'';
    let current_actor_label = org_allows_cache;
    let _ = geteuid_stub(current_actor_label);
    let _ = authorize_model_cache();
    let _ = recheck_model_authority();
    current_actor_label
}
fn geteuid_stub(s: &str) -> usize { s.len() }
fn authorize_model_cache() -> bool { true }
fn recheck_model_authority() -> bool { true }
"""


def run_self_test():
    for expected_pat, path, snippet in SELF_TEST_BANNED:
        v, stale, err = evaluate([(path, snippet)], [])
        assert not stale and not err and len(v) == 1 and v[0][:3] == (path, "handle", expected_pat), (expected_pat, v)
    assert evaluate([("src/core/h.rs", SELF_TEST_SAFE)], []) == ([], [], [])
    principal_ok = "impl Core { fn authorize_x(&self) { let _ = self.org_allows(p, perm); let _ = self.org_chain_live(p); let _ = self.authorize_reagent(c, o, a); let _ = self.familiar_allowed_by_name(n); } }"
    assert evaluate([("src/core/principal.rs", principal_ok)], []) == ([], [], [])
    rbac_ok = "impl Core { fn h(&self) { let _ = Self::org_chain_live_in(db, p); let _ = Self::org_scope_allows(c, perm); let _ = self.authorize_reagent_in_ritual(c, r, o, e, g, a); } }"
    assert evaluate([("src/core/rbac.rs", rbac_ok)], []) == ([], [], [])
    v, _, _ = evaluate([("src/core/principal.rs", 'fn authorize_x(a: &str) -> bool { a.ends_with("(admin)") }')], [])
    assert len(v) == 1 and v[0][2] == "role_suffix", v

    # Exact count passes; extra banned call in an allowlisted function fails; count drop or disappearance fails as stale.
    allow1 = [("src/core/h.rs", "handle", "org_allows", 1, "ledgered test reason")]
    assert evaluate([("src/core/h.rs", SELF_TEST_BANNED[0][2])], allow1) == ([], [], [])
    two_calls = "impl Core { fn handle(&self) { let _ = self.org_allows(p, a); let _ = self.org_allows(p, b); } }"
    v, stale, _ = evaluate([("src/core/h.rs", two_calls)], allow1)
    assert len(v) == 1 and v[0][:3] == ("src/core/h.rs", "handle", "org_allows") and not stale, (v, stale)
    allow2 = [("src/core/h.rs", "handle", "org_allows", 2, "ledgered test reason")]
    v, stale, _ = evaluate([("src/core/h.rs", SELF_TEST_BANNED[0][2])], allow2)
    assert not v and len(stale) == 1 and stale[0][:5] == ("src/core/h.rs", "handle", "org_allows", 1, 2), (v, stale)
    v, stale, _ = evaluate([("src/core/h.rs", "fn handle() {}")], allow1)
    assert not v and len(stale) == 1 and stale[0][:5] == ("src/core/h.rs", "handle", "org_allows", 0, 1), (v, stale)
    print(f"PASS: authority check self-test ({len(SELF_TEST_BANNED)} banned fixtures, comments/strings/identifiers, count checks, stale entry)")


if __name__ == "__main__":
    main()
