"""Exercise the real detached helper against an isolated portable installation.

Requires qa-update-bootstrap.py and a compiled 0.5.0 portable delivery.
Close real Sonora first: its single-instance identity intentionally remains real.
"""
from pathlib import Path
import argparse
import hashlib
import importlib.util
import json
import os
import shutil
import subprocess
import time
import zipfile

ROOT = Path(__file__).resolve().parents[1]
WORK = ROOT / "artifacts/portable-integration-20261018/process-test"
spec = importlib.util.spec_from_file_location("release_current", ROOT / "scripts/release-current.py")
release = importlib.util.module_from_spec(spec); spec.loader.exec_module(release)

def wait_for(check, seconds=50):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = check()
        if value: return value
        time.sleep(.2)
    raise RuntimeError("Process test timed out")

def read_json(path):
    try: return json.loads(path.read_text("utf-8"))
    except (FileNotFoundError, json.JSONDecodeError): return None

def close(process_id):
    if not release.windows(process_id, close=True): raise RuntimeError("QA app has no normal close window")
    wait_for(lambda: not any(p["ProcessId"] == process_id for p in release.processes()), 20)
    time.sleep(1.5)

def run(package, failure=False):
    label = "startup-failure" if failure else "success"
    target = WORK / (label + "-portable")
    stage = WORK / (label + "-stage")
    target.mkdir(); stage.mkdir()
    shutil.copy2(WORK / "bootstrap.exe", target / "Sonora.exe")
    (target / "portable.flag").write_text("QA portable\n")
    shutil.copytree(ROOT / "artifacts/portable-integration-20261018/native/data", target / "data")
    personal = target / "data/qa-preserve"; personal.mkdir()
    for name in ("lyrics.json", "cover.bin", "playlist-note.txt"):
        (personal / name).write_bytes(("keep " + name).encode())
    (target / "personal-note.txt").write_text("keep outside data")
    with zipfile.ZipFile(package) as archive:
        for entry in archive.infolist():
            if entry.filename.startswith("/") or ".." in Path(entry.filename).parts: raise RuntimeError("Unsafe QA archive")
        archive.extractall(stage)
    manifest = read_json(stage / "sonora-update.json")
    manifest["min_version"] = "0.4.9"  # Only this test-only bootstrap needs an older minimum.
    if failure:
        exe = stage / "payload/Sonora.exe"; exe.write_bytes(b"intentionally-invalid-test-executable")
        row = next(f for f in manifest["files"] if f["path"] == "Sonora.exe")
        row.update(size=exe.stat().st_size, sha256=release.digest(exe))
    release.json_write(stage / "sonora-update.json", manifest)
    env = os.environ.copy(); env["SONORA_DATA_DIR"] = str(target / "data")
    env.pop("WEBVIEW2_USER_DATA_FOLDER", None)
    old = subprocess.Popen([str(target / "Sonora.exe"), "--sonora-updated"], cwd=target, env=env, creationflags=subprocess.CREATE_NO_WINDOW)
    ready = target / ".sonora-update-ready.json"
    wait_for(lambda: (v if (v := read_json(ready)) and v.get("pid") == old.pid and v.get("version") == "0.4.9" else None))
    job = {"target": str(target), "stage": str(stage), "parent_pid": old.pid, "version": "0.5.0"}
    release.json_write(stage / "job.json", job)
    helper_path = stage / "SonoraUpdate.exe"; shutil.copy2(WORK / "bootstrap.exe", helper_path)
    helper = subprocess.Popen([str(helper_path), "--apply-update", str(stage / "job.json")], cwd=stage, env=env, creationflags=subprocess.CREATE_NO_WINDOW)
    # Helper waits on the still-live old process; it must not alter files yet.
    time.sleep(.5)
    assert release.digest(target / "Sonora.exe") == release.digest(WORK / "bootstrap.exe")
    release.windows(old.pid, close=True); old.wait(timeout=20)
    code = helper.wait(timeout=60)
    report = read_json(target / ".sonora-update-result.json")
    assert report and report["ok"] is not failure, report
    live = wait_for(lambda: next((p for p in release.processes() if Path(p["ExecutablePath"]) == target / "Sonora.exe"), None))
    time.sleep(2)
    assert release.windows(live["ProcessId"]), "Restart did not expose a native window"
    if not failure:
        assert code == 0 and read_json(ready)["version"] == "0.5.0"
        assert release.digest(target / "Sonora.exe") == release.digest(stage / "payload/Sonora.exe")
    else:
        assert code == 1 and release.digest(target / "Sonora.exe") == release.digest(WORK / "bootstrap.exe")
    close(live["ProcessId"])
    backup = next((target / ".sonora-backups").iterdir())
    before = release.audit(WORK / "bootstrap.exe", backup / "data", WORK / (label + "-before.json"))["snapshot"]
    after = release.audit(WORK / "bootstrap.exe", target / "data", WORK / (label + "-after.json"))["snapshot"]
    assert before == after, "Library identity/settings changed unexpectedly"
    for name in ("lyrics.json", "cover.bin", "playlist-note.txt"):
        assert release.digest(personal / name) == release.digest(backup / "data/qa-preserve" / name)
    assert (target / "personal-note.txt").read_text() == "keep outside data"
    return {"case": label, "passed": True, "report": report, "library_snapshot_unchanged": True, "native_restart": True}

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__); parser.add_argument("package", type=Path)
    args = parser.parse_args()
    if release.processes(): raise SystemExit("Close real Sonora before isolated process update QA")
    results = [run(args.package.resolve()), run(args.package.resolve(), True)]
    release.json_write(WORK / "summary.json", results)
    print(json.dumps(results, ensure_ascii=False), flush=True)
