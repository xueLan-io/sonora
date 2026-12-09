r"""Build, preserve the actual portable profile, activate, then retire old deliveries.

Usage: npm run release:current
       python scripts/release-current.py --prepare-only
       python scripts/release-current.py --activate D:\...\Sonora-x-portable
The ZIP always contains an empty profile. Personal data stays local, backed up.
"""
from pathlib import Path
import argparse
import base64
import ctypes
from ctypes import wintypes
import datetime as dt
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
RELEASE_ROOT = ROOT.parent
PATTERN = re.compile(r"Sonora-\d+\.\d+\.\d+(?:-[A-Za-z0-9]+)*-portable\Z")
RUNTIME = {"Sonora.exe", "portable.flag", "qkkdecrypt", "qkkdecrypt-source.zip", "docs", "使用说明.txt", "release-manifest.json", "licenses", "media", "THIRD-PARTY-NOTICES.md", "plugins"}
# 历次手工替换留下的 Sonora.exe.bak-*（多为数 MB 到数十 MB 的旧二进制）既不是运行时
# 也不是用户资料，迁移与备份时一律跳过，否则每次升级都会把它们整批搬进新版本目录。
PERSONAL_SKIP = re.compile(r"Sonora\.exe\.bak-", re.I)

def run(args, **kw):
    return subprocess.run([str(a) for a in args], cwd=ROOT, check=True, **kw)

def ps(source):
    encoded = base64.b64encode(source.encode("utf-16le")).decode("ascii")
    raw = run(["powershell", "-NoProfile", "-EncodedCommand", encoded], capture_output=True).stdout
    return raw.decode("utf-8-sig").strip()

def json_write(path, value):
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()

def no_links(path):
    info = path.lstat()
    if path.is_symlink() or (getattr(info, "st_file_attributes", 0) & 0x400):
        raise RuntimeError(f"Refusing a reparse point: {path}")
    if path.is_dir():
        for item in path.iterdir(): no_links(item)

def delivery(path):
    path = path.absolute()
    if path.parent != RELEASE_ROOT or not PATTERN.fullmatch(path.name):
        raise RuntimeError(f"Not a managed Sonora delivery: {path}")
    no_links(path)
    if not (path / "Sonora.exe").is_file() or not (path / "portable.flag").is_file():
        raise RuntimeError(f"Portable delivery markers missing: {path}")
    return path

def processes():
    value = ps("[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); @(Get-CimInstance Win32_Process -Filter \"name='Sonora.exe'\" | Select-Object ProcessId,ExecutablePath) | ConvertTo-Json -Compress")
    data = json.loads(value or "[]")
    return data if isinstance(data, list) else [data]

def shortcut(target=None):
    link = Path(os.environ["APPDATA"]) / "Microsoft/Windows/Start Menu/Programs/Sonora.lnk"
    # Base64 transports paths without constructing executable PowerShell fragments.
    payload = base64.b64encode(json.dumps({"link": str(link), "target": str(target) if target else None}).encode()).decode()
    return json.loads(ps("[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); "
        f"$v=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{payload}')) | ConvertFrom-Json; "
        "$s=(New-Object -ComObject WScript.Shell).CreateShortcut($v.link); "
        "if($v.target){$s.TargetPath=$v.target;$s.WorkingDirectory=[IO.Path]::GetDirectoryName($v.target);$s.IconLocation=$v.target+',0';$s.Description='声屿 Sonora';$s.Save()}; "
        "@{link=$v.link;target=$s.TargetPath;workingDirectory=$s.WorkingDirectory} | ConvertTo-Json -Compress"))

def relocate_registered_paths(source, target, backup):
    """Preserve previously opted-in associations when developer activation moves EXE."""
    import winreg
    old_command = f'"{source / "Sonora.exe"}" "%1"'
    new_command = f'"{target / "Sonora.exe"}" "%1"'
    changes = []
    for kind in ("Audio", "Video"):
        path = f"Software\\Classes\\Sonora.{kind}\\shell\\open\\command"
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, path) as key:
                value, value_type = winreg.QueryValueEx(key, "")
        except FileNotFoundError:
            continue
        if value != old_command: continue
        changes.append({"key": path, "name": "", "before": value, "after": new_command, "type": value_type})
        icon_path = f"Software\\Classes\\Sonora.{kind}\\DefaultIcon"
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, icon_path) as key:
                icon, icon_type = winreg.QueryValueEx(key, "")
            if icon == f'"{source / "Sonora.exe"}",0':
                changes.append({"key": icon_path, "name": "", "before": icon, "after": f'"{target / "Sonora.exe"}",0', "type": icon_type})
        except FileNotFoundError: pass
    json_write(backup / "registered-path-changes.json", changes)
    for change in changes:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, change["key"], 0, winreg.KEY_READ | winreg.KEY_SET_VALUE) as key:
            if winreg.QueryValueEx(key, change["name"])[0] != change["before"]:
                raise RuntimeError("Registration changed concurrently; old releases retained")
            winreg.SetValueEx(key, change["name"], 0, change["type"], change["after"])
            if winreg.QueryValueEx(key, change["name"])[0] != change["after"]: raise RuntimeError("Registration path verification failed")
    if changes: ctypes.windll.shell32.SHChangeNotify(0x08000000, 0, None, None)
    return len(changes)

def windows(pid, close=False):
    user = ctypes.windll.user32
    found = []
    callback_type = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def visit(hwnd, _):
        owner = wintypes.DWORD()
        user.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
        if owner.value == pid and user.IsWindowVisible(hwnd):
            found.append(hwnd)
            if close: user.PostMessageW(hwnd, 0x0010, 0, 0)
        return True
    callback = callback_type(visit)
    user.EnumWindows(callback, 0)
    return found

def stop(current):
    for item in current:
        if not windows(item["ProcessId"], close=True):
            raise RuntimeError("The current player has no visible window; use its normal exit before retrying")
    # 应用自身的退出上限更长：引擎关停最多等 15 秒，之后还有 10 秒的强制退出保底（shutdown.rs）。
    # 这里必须等得比它久，否则正常退出还没走完就会被判成“退不出”。
    deadline = time.monotonic() + 45
    ids = {p["ProcessId"] for p in current}
    while any(p["ProcessId"] in ids for p in processes()):
        if time.monotonic() > deadline:
            raise RuntimeError("Normal window close did not exit; old installation and data are preserved")
        time.sleep(.4)
    time.sleep(1)  # Let WebView children release profile handles.

def manifest(directory):
    no_links(directory)
    return {str(p.relative_to(directory)): {"bytes": p.stat().st_size, "sha256": digest(p)}
            for p in sorted(directory.rglob("*")) if p.is_file()}

def copy_personal(source, target):
    target.mkdir(exist_ok=True, parents=True)
    skipped = 0
    for p in source.iterdir():
        if PERSONAL_SKIP.match(p.name):
            skipped += p.stat().st_size if p.is_file() else 0
            continue
        if p.name in RUNTIME: continue
        dest = target / p.name
        if dest.exists(): raise RuntimeError(f"Refusing to overwrite personal data: {dest}")
        if p.is_dir(): shutil.copytree(p, dest)
        else: shutil.copy2(p, dest)
    if skipped:
        print(f"跳过 {source.name} 里的旧 Sonora.exe.bak-*：{skipped / 1048576:.0f} MB", flush=True)

def normalized_path(value):
    value = value.replace("/", "\\")
    if value[:8].lower() == "\\\\?\\unc\\": return "\\\\" + value[8:]
    return value[4:] if value.startswith("\\\\?\\") else value

def relocate(value, mappings):
    if isinstance(value, str):
        extended = value.replace("/", "\\").startswith("\\\\?\\")
        normalized = normalized_path(value)
        for old, new in mappings:
            old = normalized_path(old).rstrip("\\")
            if normalized.lower() == old.lower() or normalized.lower().startswith(old.lower() + "\\"):
                target = normalized_path(new).rstrip("\\") + normalized[len(old):]
                return ("\\\\?\\UNC\\" + target[2:] if target.startswith("\\\\") else "\\\\?\\" + target) if extended else target
        return value
    if isinstance(value, list): return [relocate(v, mappings) for v in value]
    if isinstance(value, dict): return {k: relocate(v, mappings) for k, v in value.items()}
    return value

def assert_detached(value, roots):
    if isinstance(value, str):
        text = normalized_path(value).lower()
        for root in roots:
            root = normalized_path(str(root)).rstrip("\\").lower()
            if text == root or text.startswith(root + "\\"):
                raise RuntimeError("An old-release reference remains; cleanup is blocked: " + value)
    elif isinstance(value, list):
        for item in value: assert_detached(item, roots)
    elif isinstance(value, dict):
        for item in value.values(): assert_detached(item, roots)

def audit(exe, profile, output, mappings=None):
    run([exe, "--release-profile", profile, output] + ([mappings] if mappings else []), timeout=120)
    return json.loads(output.read_text("utf-8"))

def publish_sources(version):
    """对应源码不再进包，改作发行附件：GPL / LGPL 的供源义务由这两个附件承担。"""
    published = []
    for label, relative, name in (
        ("ffmpeg", "tools/media/FFmpeg-corresponding-source.zip", f"Sonora-{version}-ffmpeg-source.zip"),
        ("libmpv", "tools/video/Video-corresponding-source.zip", f"Sonora-{version}-libmpv-source.zip"),
    ):
        for stale in RELEASE_ROOT.glob(f"Sonora-*-{label}-source.zip*"):
            stale.unlink()
        target = RELEASE_ROOT / name
        shutil.copyfile(ROOT / relative, target)
        checksum = digest(target)
        (RELEASE_ROOT / (name + ".sha256")).write_text(checksum + "  " + name + "\n", encoding="utf-8")
        published.append({"file": name, "bytes": target.stat().st_size, "sha256": checksum})
    return published

def prepare(skip_tests=False):
    run([sys.executable, "scripts/verify-media.py"])
    run([sys.executable, "scripts/verify-video.py"])
    if skip_tests:
        print("SKIP npm test (--skip-tests)", flush=True)
    else:
        run(["cmd", "/c", "npm", "test"])
    for pattern in ("release_paths", "commands::settings::tests", "release_data_roundtrip"):
        run(["cargo", "+1.97.1", "test", "--offline", "--manifest-path", "src-tauri/Cargo.toml", "--lib", pattern])
    run(["node", "scripts/build-decrypt.mjs"])
    run([sys.executable, "scripts/collect-licenses.py"])
    run(["cargo", "+1.97.1", "build", "--offline", "--release", "--manifest-path", "src-tauri/Cargo.toml"])
    version = json.loads((ROOT / "package.json").read_text("utf-8"))["version"]
    name = f"Sonora-{version}-listening-{dt.datetime.now():%Y%m%d%H%M%S}-portable"
    target = RELEASE_ROOT / name
    # 解密后台是外置组件：源码/venv 缺席时用当前解释器，由打包脚本自行跳过解密目录。
    package_python = ROOT / "tools/qkkdecrypt/.venv/Scripts/python.exe"
    if not package_python.is_file(): package_python = Path(sys.executable)
    run([package_python, ROOT / "scripts/package-decrypt-portable.py", target, "--listening"])
    print("Corresponding sources:", json.dumps(publish_sources(version), ensure_ascii=False), flush=True)
    # NSIS 安装包：关联注册/清理由 installer hooks 复用应用自身代码路径，见 docs 便携集成与格式扩展实施记录。
    for old_setup in RELEASE_ROOT.glob("Sonora-*-x64-setup.exe*"):
        old_setup.unlink()
    run(["cmd", "/c", "npx", "tauri", "build", "--bundles", "nsis"])
    setup_src = ROOT / "src-tauri/target/release/bundle/nsis" / f"Sonora_{version}_x64-setup.exe"
    setup = RELEASE_ROOT / f"Sonora-{version}-x64-setup.exe"
    shutil.copyfile(setup_src, setup)
    (RELEASE_ROOT / f"Sonora-{version}-x64-setup.exe.sha256").write_text(digest(setup) + "  " + setup.name + "\n", encoding="utf-8")
    print("NSIS installer:", setup, flush=True)
    return target

def activate(target):
    target = delivery(target)
    if any((target / "data").iterdir()): raise RuntimeError("Activation requires an empty packaged profile")
    archive = Path(str(target) + ".zip")
    checksum = Path(str(archive) + ".sha256").read_text("utf-8").split()[0]
    if digest(archive) != checksum: raise RuntimeError("ZIP checksum mismatch")
    import zipfile
    with zipfile.ZipFile(archive) as z:
        if z.testzip() is not None: raise RuntimeError("ZIP CRC failure")
        if hashlib.sha256(z.read(target.name + "/Sonora.exe")).hexdigest() != digest(target / "Sonora.exe"):
            raise RuntimeError("EXE and distributable do not match")
    old = [delivery(p) for p in RELEASE_ROOT.iterdir() if p.is_dir() and PATTERN.fullmatch(p.name) and p != target]
    running = processes()
    paths = {Path(p["ExecutablePath"]).parent for p in running}
    if len(paths) > 1: raise RuntimeError("Multiple real/test players are running; close test instances first")
    source = delivery(next(iter(paths)) if paths else Path(shortcut()["target"]).parent)
    if source not in old: raise RuntimeError("Current shortcut/running player is not a superseded delivery")
    if not (source / "data/library.redb").is_file(): raise RuntimeError("Current profile missing")
    backup = RELEASE_ROOT / "数据备份" / f"升级-{dt.datetime.now():%Y%m%d-%H%M%S}"
    backup.mkdir(parents=True, exist_ok=False)
    result = {"source": str(source), "current": str(target), "backup": str(backup), "old": [str(p) for p in old], "phase": "identified"}
    report = backup / "upgrade-report.json"
    json_write(report, result)
    print("Closing current player normally", flush=True)
    stop(running)
    print("Backing up every unique previous portable profile and personal file", flush=True)
    saved = {}
    for path in old:
        dest = backup / path.name
        copy_personal(path, dest)
        hashes = manifest(dest)
        # Compare the snapshot directly to its original before changing anything.
        for name, info in hashes.items():
            if digest(path / name) != info["sha256"]: raise RuntimeError(f"Backup mismatch: {path / name}")
        saved[path.name] = hashes
    json_write(backup / "backup-sha256.json", saved)
    result["phase"] = "backed-up"; json_write(report, result)
    before = audit(target / "Sonora.exe", source / "data", backup / "before.json")["snapshot"]
    # Empty data is the only pre-existing personal directory in a fresh package.
    (target / "data").rmdir()
    copy_personal(backup / source.name, target)
    mappings = [(str(p), str(target if p == source else backup / p.name)) for p in old]
    mapping_file = backup / "path-mappings.json"; json_write(mapping_file, mappings)
    after = audit(target / "Sonora.exe", target / "data", backup / "after.json", mapping_file)
    expected = relocate(before, mappings)
    if after["snapshot"] != expected:
        json_write(backup / "expected.json", expected)
        raise RuntimeError("Data snapshot comparison failed; old deliveries are preserved")
    assert_detached(after["snapshot"], old)
    preserved_available = [key for key, t in before["tracks"].items() if Path(t["path"]).is_file()]
    if any(not Path(after["snapshot"]["tracks"][key]["path"]).is_file() for key in preserved_available):
        raise RuntimeError("A previously available song is unavailable after migration; cleanup blocked")
    # All ordinary caches/media remain byte-identical. JSON paths and databases may be migrated.
    excluded = {"library.redb", "library.stats.sqlite", "library.stats.sqlite-wal", "library.stats.sqlite-shm"}
    for name, info in saved[source.name].items():
        p = Path(name)
        if p.parts[0] == "data" and (p.name in excluded or p.suffix.lower() == ".json"): continue
        if digest(target / name) != info["sha256"]: raise RuntimeError(f"Copied personal asset changed: {name}")
    result.update(phase="data-verified", tracks=len(before["tracks"]), playlists=len(before["playlists"]), available_tracks=after["snapshot"]["available_tracks"], changed_paths=after["changed_paths"], changed_json_files=after["changed_json_files"])
    json_write(report, result)
    print("Starting the latest version with preserved data", flush=True)
    env = os.environ.copy()
    for key in ("SONORA_DATA_DIR", "WEBVIEW2_USER_DATA_FOLDER", "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"): env.pop(key, None)
    process = subprocess.Popen([str(target / "Sonora.exe")], cwd=target, env=env, creationflags=subprocess.CREATE_NO_WINDOW)
    deadline = time.monotonic() + 25
    while not windows(process.pid):
        if process.poll() is not None or time.monotonic() > deadline:
            raise RuntimeError("Latest player did not open; old releases and backup retained")
        time.sleep(.4)
    time.sleep(3)
    if process.poll() is not None: raise RuntimeError("Latest player exited during startup; old releases retained")
    result["shortcut"] = shortcut(target / "Sonora.exe")
    if Path(result["shortcut"]["target"]) != target / "Sonora.exe": raise RuntimeError("Start Menu target mismatch")
    result["registered_paths_relocated"] = relocate_registered_paths(source, target, backup)
    result.update(phase="activated", pid=process.pid, exe_sha256=digest(target / "Sonora.exe"), zip_sha256=checksum)
    json_write(report, result)
    print("Latest player and Start Menu verified; retiring superseded delivery files", flush=True)
    # Re-resolve every destructive target immediately before removal, within RELEASE_ROOT only.
    current_paths = {Path(p["ExecutablePath"]).parent for p in processes()}
    removed = []
    for path in old:
        delivery(path)
        if path in current_paths or path == target: raise RuntimeError("Refusing to delete a running/latest version")
        if manifest(backup / path.name) != saved[path.name]: raise RuntimeError("Preserved backup no longer matches")
        shutil.rmtree(path); removed.append(str(path))
        superseded_archives = [Path(str(path) + suffix) for suffix in (".zip", ".zip.sha256")]
        old_update = path.parent / (path.name.removesuffix("-portable") + ".sonora-update.zip")
        superseded_archives.extend([old_update, Path(str(old_update) + ".sha256")])
        for p in superseded_archives:
            if p.exists():
                if p.parent != RELEASE_ROOT: raise RuntimeError("Archive outside delivery root")
                no_links(p); p.unlink(); removed.append(str(p))
    if any(not Path(after["snapshot"]["tracks"][key]["path"]).is_file() for key in preserved_available):
        raise RuntimeError("A media reference failed after cleanup; preserved backup is available")
    result.update(phase="complete", removed=removed, references_detached=True, media_verified_after_cleanup=len(preserved_available))
    json_write(report, result)
    json_write(target / "release-manifest.json", result)
    print(json.dumps(result, ensure_ascii=False), flush=True)

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--prepare-only", action="store_true")
    parser.add_argument("--activate", type=Path)
    parser.add_argument("--skip-tests", action="store_true", help="跳过偶发时序敏感的 npm test（打包前另跑 cargo test）")
    args = parser.parse_args()
    if os.name != "nt": raise SystemExit("This current-installation workflow targets Windows")
    candidate = args.activate or prepare(skip_tests=args.skip_tests)
    if args.prepare_only: print(candidate)
    else: activate(candidate)
