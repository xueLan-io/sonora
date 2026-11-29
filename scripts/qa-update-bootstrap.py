"""Build an isolated 0.4.9 updater bootstrap; restore production metadata afterwards.

Test-only predecessor: same updater code, distinct version to exercise a genuine
0.4.9 -> 0.5.0 process replacement without publishing a fictitious release.
"""
from pathlib import Path
import re
import shutil
import subprocess

ROOT = Path(__file__).resolve().parents[1]
OUTPUT = ROOT / "artifacts/portable-integration-20261018/process-test/bootstrap.exe"

def main():
    if OUTPUT.exists(): raise RuntimeError("Bootstrap already exists")
    paths = [ROOT / "src-tauri/Cargo.toml", ROOT / "src-tauri/tauri.conf.json", ROOT / "src-tauri/Cargo.lock"]
    originals = {p: p.read_bytes() for p in paths}
    temporary = {}
    try:
        for path in paths[:2]:
            before = originals[path]
            if path.suffix == ".toml":
                after, count = re.subn(rb'(?m)^version = "0\.5\.0"', b'version = "0.4.9"', before, count=1)
            else:
                after, count = re.subn(rb'"version": "0\.5\.0"', b'"version": "0.4.9"', before, count=1)
            if count != 1: raise RuntimeError(f"Unexpected production version in {path}")
            temporary[path] = after
            path.write_bytes(after)
        subprocess.run(["cargo", "+1.97.1", "build", "--offline", "--manifest-path", "src-tauri/Cargo.toml"], cwd=ROOT, check=True)
        OUTPUT.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / "src-tauri/target/debug/sonora.exe", OUTPUT)
        print(OUTPUT, flush=True)
    finally:
        for path in paths[:2]:
            if path in temporary:
                if path.read_bytes() != temporary[path]: raise RuntimeError(f"Concurrent metadata edit: {path}; preserve before restoration")
                path.write_bytes(originals[path])
        paths[2].write_bytes(originals[paths[2]])

if __name__ == "__main__": main()
