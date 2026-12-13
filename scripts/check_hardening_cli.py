"""Exercise waited outcomes and local verification with a disposable core."""
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile

BIN = Path(__file__).resolve().parents[1] / "target/debug/summonr"


def check(root):
    env = dict(os.environ, SUMMONR_HOME=str(root / "home"))

    def call(exit_code, *args):
        process = subprocess.run([BIN, *args, "--json"], env=env, cwd=root,
                                 capture_output=True, timeout=30, check=False)
        assert process.returncode == exit_code, (args, process)
        reply = json.loads(process.stdout)
        assert reply["schema_version"] == 1
        print(exit_code, *args[:2], reply.get("outcome"))
        return reply["data"]

    def save(name, steps, **fields):
        path = root / (name + ".json")
        path.write_text(json.dumps(dict(ritual=name, steps=steps, **fields)))
        call(0, "inscribe", path)

    try:
        call(2, "run", "--not-a-clause")
        policy = root / "policy"
        policy.write_text("before")
        on = {"root": str(root)}
        read = dict(id="r", operation="file.read_text", arguments=dict(on, path="policy"))
        write = dict(id="w", operation="file.write_text", hold=True,
                     arguments=dict(on, path="out", text="${steps.r.output.text}"))
        actions = ["read_text", "write_text"]
        needs = [dict(reagent="file", action=a, on=on) for a in actions]
        save("gate", [read, write], requires=needs)
        call(4, "run", "gate", "--wait")
        for action in actions:
            call(0, "allow", "gate", "--from", "file", "--select", action, "--on", f"root={root}")
        cassette = root / "tape.json"
        held = call(6, "run", "gate", "--wait", "--record", cassette)
        assert held["outcome"] == "held"
        db = next(root.rglob("summonr.db"))
        with sqlite3.connect(db) as conn:
            pid, = conn.execute("SELECT id FROM petitions WHERE status='pending'").fetchone()
            policy.write_text("after")
            stale = call(5, "petition", "permit", pid)
            assert stale["decided"][0]["status"] == "stale"
            assert not (root / "out").exists()
            save("pure", [dict(id="n", operation="data.count", arguments={"value": [1]})])
            run = call(0, "run", "pure", "--wait")
            assert run["outcome"] == "returned"
            assert call(12, "run", "pure", "--wait", "--replay", cassette, "--strict")["outcome"] == "drifted"
            save("spent", [read], requires=needs[:1], mana={"tool_calls": 0})
            call(0, "allow", "spent", "--from", "file", "--select", "read_text", "--on", f"root={root}")
            assert call(10, "run", "spent", "--wait")["outcome"] == "exhausted"
            policy.write_bytes(b"\xff")
            assert call(11, "run", "gate", "--wait")["outcome"] == "invalid"
            assert call(0, "verify")["ok"]
            for table, key in [("events", "summon"), ("summons", "id")]:
                conn.execute(f"DELETE FROM {table} WHERE {key}=?", (run["id"],))
            conn.commit()
            verification = call(15, "verify")
            assert verification["ok"] is False
            assert verification["unexplained_missing"] == [run["id"]]
    finally:
        subprocess.run([BIN, "core", "stop"], cwd=root, env=env, capture_output=True, timeout=15)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="sr-proof-") as directory:
        check(Path(directory))
