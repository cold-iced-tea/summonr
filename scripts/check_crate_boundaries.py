"""Offline regression checks for Summonr's workspace and CLI facade."""
import pathlib
import tomllib

ROOT = pathlib.Path(__file__).resolve().parents[1]


def check_manifest(path):
    manifest = tomllib.loads(path.read_text())
    for table in (manifest, *manifest.get("target", {}).values()):
        for section in ("dependencies", "build-dependencies"):
            for name, value in table.get(section, {}).items():
                package = value.get("package", name) if isinstance(value, dict) else name
                assert package != "summonr-test-support", (path, section, name)


if __name__ == "__main__":
    for path in [ROOT / "Cargo.toml", *ROOT.glob("crates/*/Cargo.toml")]:
        check_manifest(path)
    main = (ROOT / "src/main.rs").read_text().split("mod cli;")[0]
    assert "summonr_core::*" not in main
    assert "summonr_ritual::ritual" in main
    assert "store," not in main
    for module in ("keys", "ritual", "util"):
        facade = (ROOT / f"crates/summonr-core/src/{module}.rs").read_text()
        assert not any(line.startswith("pub use summonr_") and "::*" in line
                       for line in facade.splitlines()), module
