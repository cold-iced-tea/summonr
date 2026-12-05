#!/usr/bin/env python3
"""End-to-end check for Signed Org Tree (Phase 1).
Standard library only; uses isolated temp homes and stops every core cleanly.
"""
import json
import os
import pathlib
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
ROOT = pathlib.Path(__file__).resolve().parents[1]
BINARY = ROOT / 'target/debug/summonr'


def run(*args, env, check=True, as_json=True):
    cmd = [str(BINARY), *args]
    if as_json:
        cmd.append('--json')
    res = subprocess.run(cmd, env=env, text=True, capture_output=True, timeout=20)
    if check and res.returncode != 0:
        raise AssertionError(f'command {cmd} failed ({res.returncode}):\nSTDOUT: {res.stdout}\nSTDERR: {res.stderr}')
    if as_json and res.stdout.strip():
        return res, json.loads(res.stdout)
    return res, res.stdout


def mcp_call(name, tool, arguments, env):
    msg = {
        'jsonrpc': '2.0',
        'id': 1,
        'method': 'tools/call',
        'params': {'name': tool, 'arguments': arguments},
    }
    res = subprocess.run(
        [str(BINARY), 'mcp', '--name', name],
        env=env,
        input=json.dumps(msg) + '\n',
        text=True,
        capture_output=True,
        timeout=20,
    )
    assert res.returncode == 0, f'mcp --name {name} failed: {res.stderr}'
    replies = [json.loads(line) for line in res.stdout.splitlines() if line.strip()]
    assert replies, f'no MCP reply from {name}: {res.stderr}'
    return replies[0]['result']


def check_lockout_refused():
    """Activation without an unexpired full-chain admin (rpc '*') must be refused (exit 5)."""
    with tempfile.TemporaryDirectory(prefix='summonr-org-lockout-') as tmp:
        home = pathlib.Path(tmp)
        env = dict(os.environ, SUMMONR_HOME=str(home))
        env.pop('SUMMONR_SIGNER', None)
        try:
            root_key = home / 'root.key'
            bob_key = home / 'bob.key'
            _, rk = run('key', 'new', str(root_key), env=env)
            _, bk = run('key', 'new', str(bob_key), env=env)
            run('org', 'init', '--key', rk['data']['key'], env=env)

            _, bob_charter = run(
                'org', 'charter', 'summoner', 'bob',
                '--key', bk['data']['key'],
                '--parent', 'root',
                '--template', 'reviewer',
                '--custody', 'device',
                '--signing', str(root_key),
                env=env,
                as_json=False,
            )
            bob_file = home / 'bob.charter.json'
            bob_file.write_text(bob_charter)
            run('org', 'admit', str(bob_file), env=env)

            res, body = run('org', 'activate', env=env, check=False)
            assert res.returncode == 5, f'expected exit 5 on reviewer-only activate, got {res.returncode}: {body}'
            assert 'rpc `*`' in body['error']['message'], f'expected rpc `*` in lockout error: {body}'
        finally:
            subprocess.run([str(BINARY), 'core', 'stop'], env=env, capture_output=True)


def check_org_scenario():
    with tempfile.TemporaryDirectory(prefix='summonr-org-check-') as tmp:
        home = pathlib.Path(tmp)
        env = dict(os.environ, SUMMONR_HOME=str(home))
        env.pop('SUMMONR_SIGNER', None)
        kash_key = home / 'kash.key'
        kash_env = dict(env, SUMMONR_SIGNER=str(kash_key))

        try:
            # Inscribe two pure deterministic rituals for offline MCP checks.
            for rname in ('repo-status', 'commit-work'):
                rf = home / f'{rname}.yaml'
                rf.write_text(json.dumps({
                    'ritual': rname,
                    'essence': {'requests': 0, 'time': '1m'},
                    'steps': [{
                        'id': 's',
                        'operation': 'data.merge',
                        'arguments': {'left': {}, 'right': {'ritual': rname, 'ok': True}},
                    }],
                    'return': {'ritual': rname, 'ok': True},
                }))
                run('save', str(rf), env=env)

            # 1. Root key and kash (admin).
            root_key = home / 'root.key'
            _, rk = run('key', 'new', str(root_key), env=env)
            _, kk = run('key', 'new', str(kash_key), env=env)
            run('org', 'init', '--key', rk['data']['key'], env=env)

            _, kash_charter = run(
                'org', 'charter', 'summoner', 'kash',
                '--key', kk['data']['key'],
                '--parent', 'root',
                '--template', 'admin',
                '--custody', 'device',
                '--signing', str(root_key),
                env=env,
                as_json=False,
            )
            (home / 'kash.charter.json').write_text(kash_charter)
            run('org', 'admit', str(home / 'kash.charter.json'), env=env)

            # 2. claude, codex, and gemini as familiars under kash.
            fam_dir = home / 'config' / 'familiars'
            fam_dir.mkdir(parents=True, exist_ok=True)
            for fname, rituals in (
                ('claude', ['repo-status', 'commit-work']),
                ('codex', ['repo-status']),
                ('gemini', ['repo-status']),
            ):
                fkey = fam_dir / f'{fname}.key'
                _, fk = run('key', 'new', str(fkey), env=env)
                sfile = home / f'{fname}.scope.json'
                sfile.write_text(json.dumps({'rituals': rituals, 'grants': [], 'rpc': []}))
                _, fcharter = run(
                    'org', 'charter', 'familiar', fname,
                    '--key', fk['data']['key'],
                    '--parent', 'kash',
                    '--scope', str(sfile),
                    '--custody', 'hosted',
                    '--signing', str(kash_key),
                    env=env,
                    as_json=False,
                )
                cfile = home / f'{fname}.charter.json'
                cfile.write_text(fcharter)
                run('org', 'admit', str(cfile), env=env)

            # 3. maria with rituals:[repo-status], and scribe under maria.
            maria_key = home / 'maria.key'
            _, mk = run('key', 'new', str(maria_key), env=env)
            maria_scope = home / 'maria.scope.json'
            maria_scope.write_text(json.dumps({'rituals': ['repo-status'], 'grants': [], 'rpc': ['org_admit']}))
            _, mcharter = run(
                'org', 'charter', 'summoner', 'maria',
                '--key', mk['data']['key'],
                '--parent', 'kash',
                '--scope', str(maria_scope),
                '--custody', 'device',
                '--signing', str(kash_key),
                env=env,
                as_json=False,
            )
            (home / 'maria.charter.json').write_text(mcharter)
            run('org', 'admit', str(home / 'maria.charter.json'), env=env)

            scribe_key = fam_dir / 'scribe.key'
            _, sk = run('key', 'new', str(scribe_key), env=env)
            scribe_scope = home / 'scribe.scope.json'
            scribe_scope.write_text(json.dumps({'rituals': ['repo-status'], 'grants': [], 'rpc': []}))
            _, scharter = run(
                'org', 'charter', 'familiar', 'scribe',
                '--key', sk['data']['key'],
                '--parent', 'maria',
                '--scope', str(scribe_scope),
                '--custody', 'hosted',
                '--signing', str(maria_key),
                env=env,
                as_json=False,
            )
            (home / 'scribe.charter.json').write_text(scharter)
            run('org', 'admit', str(home / 'scribe.charter.json'), env=env)

            # 4. Activate.
            _, act = run('org', 'activate', env=env)
            assert act['data']['status'] == 'active', act

            # Assertion A: unsigned calls are refused.
            res_u, body_u = run('org', 'tree', env=env, check=False)
            assert res_u.returncode == 4, f'expected unsigned refusal exit 4, got {res_u.returncode}: {body_u}'

            # Assertion B: signed as kash, org tree shows six principals.
            _, tree = run('org', 'tree', env=kash_env)
            names = sorted(n['name'] for n in tree['data']['nodes'])
            assert names == ['claude', 'codex', 'gemini', 'kash', 'maria', 'scribe'], f'unexpected nodes: {names}'

            # Assertion C: maria issuing scribe with commit-work is refused at admit.
            bad_scope = home / 'scribe-bad.scope.json'
            bad_scope.write_text(json.dumps({'rituals': ['repo-status', 'commit-work'], 'grants': [], 'rpc': []}))
            maria_env = dict(env, SUMMONR_SIGNER=str(maria_key))
            _, bad_charter = run(
                'org', 'charter', 'familiar', 'scribe',
                '--key', sk['data']['key'],
                '--parent', 'maria',
                '--scope', str(bad_scope),
                '--custody', 'hosted',
                '--signing', str(maria_key),
                '--seq', '2',
                env=maria_env,
                as_json=False,
            )
            (home / 'scribe-bad.charter.json').write_text(bad_charter)
            res_bad, body_bad = run('org', 'admit', str(home / 'scribe-bad.charter.json'), env=maria_env, check=False)
            assert res_bad.returncode == 2, f'expected exit 2 on wider charter, got {res_bad.returncode}: {body_bad}'
            assert 'commit-work' in body_bad['error']['message'], body_bad

            # Assertion D: codex calling commit-work over mcp --name codex is refused, repo-status is allowed.
            denied_codex = mcp_call('codex', 'run_ritual', {'name': 'commit-work', 'inputs': {}}, env)
            assert denied_codex.get('isError'), f'expected codex commit-work refused: {denied_codex}'
            ok_codex = mcp_call('codex', 'run_ritual', {'name': 'repo-status', 'inputs': {}}, env)
            assert not ok_codex.get('isError'), f'expected codex repo-status allowed: {ok_codex}'
            assert ok_codex['structuredContent']['result']['ritual'] == 'repo-status', ok_codex

            # Assertion E: after kash re-charters maria with empty scope, scribe's repo-status is refused naming maria.
            empty_scope = home / 'empty.scope.json'
            empty_scope.write_text(json.dumps({'rituals': [], 'grants': [], 'rpc': []}))
            _, maria_c2 = run(
                'org', 'charter', 'summoner', 'maria',
                '--key', mk['data']['key'],
                '--parent', 'kash',
                '--scope', str(empty_scope),
                '--custody', 'device',
                '--signing', str(kash_key),
                '--seq', '2',
                env=kash_env,
                as_json=False,
            )
            (home / 'maria-2.charter.json').write_text(maria_c2)
            run('org', 'admit', str(home / 'maria-2.charter.json'), env=kash_env)

            denied_scribe = mcp_call('scribe', 'run_ritual', {'name': 'repo-status', 'inputs': {}}, env)
            assert denied_scribe.get('isError'), f'expected scribe repo-status refused after narrowing maria: {denied_scribe}'
            text = json.dumps(denied_scribe)
            assert 'maria' in text, f'expected refusal to name maria, got: {text}'

            # Clean shutdown signed as kash.
            run('core', 'stop', env=kash_env)
        finally:
            subprocess.run([str(BINARY), 'core', 'stop'], env=kash_env, capture_output=True)


def main():
    if not BINARY.exists():
        raise SystemExit(f'missing binary {BINARY}; run `cargo build` first')
    check_lockout_refused()
    check_org_scenario()
    print('check_org.py: all org-tree phase-1 assertions passed')


if __name__ == '__main__':
    main()
