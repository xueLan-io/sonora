"""调试升级一键脚本：干净便携包 → 迁数据 → 滚动单备份 → 清理旧版本 → 规范 dev 更新包。

与 release-current.py（正规全套，含 NSIS、对应源码、完整校验）的区别：
  - 只生成干净便携目录和 dev 更新包，不打 NSIS、不留分发 ZIP、不产出对应源码附件
  - 清单带 dev 标志：允许与当前同版本重装，不必靠抬版本号绕校验
  - 更新包版本取 package.json 的真实版本，与 EXE 自报版本始终一致
  - 每次运行保存一次数据备份，成功后删掉旧备份，始终只有一个且数据最新

用法：
  dev-update.cmd                 编译 release + 全流程
  dev-update.cmd --no-build      不重新编译，但会拒绝明显过期的 release EXE
  dev-update.cmd --start         流程结束后启动新版（默认只更新快捷方式，不启动）
  dev-update.cmd --no-version-check  跳过库快照一致性校验（不建议，路径仍会迁移）
  dev-update.cmd --dry-run       只打印将要使用的包、目标和备份，不改任何文件
"""
from pathlib import Path
import argparse
import datetime as dt
import hashlib
import importlib.util
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
RELEASE_ROOT = ROOT.parent
PATTERN = re.compile(r"Sonora-\d+\.\d+\.\d+(?:-[A-Za-z0-9]+)*-portable\Z")
BACKUP_ROOT = RELEASE_ROOT / "数据备份"
WEBVIEW_DIR = "webview"
BUILD_LOG = ROOT / "artifacts" / "dev-build.log"


def configure_console():
    """Windows 控制台/管道可能是 GBK 或 cp1252；中文打印不能把流程自身弄崩。"""
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8", errors="replace")
        except (AttributeError, OSError):
            pass


def load_module(name, filename):
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts" / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def run(args, **kw):
    return subprocess.run([str(a) for a in args], cwd=ROOT, check=True, **kw)


def sha256(path):
    with path.open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def force_rmtree(path):
    def onerror(func, p, _exc):
        os.chmod(p, stat.S_IWRITE)
        func(p)
    shutil.rmtree(path, onerror=onerror)


def hashed_manifest(root, skip_webview=True):
    """备份校验用：逐文件 SHA-256；webview 是可重建缓存，不纳入用户数据快照。"""
    result = {}
    for path in root.rglob("*"):
        if not path.is_file():
            continue
        relative = path.relative_to(root)
        if skip_webview and WEBVIEW_DIR in relative.parts:
            continue
        result[relative.as_posix()] = {"size": path.stat().st_size, "sha256": sha256(path)}
    return result


def sized_manifest(root, skip_webview=True):
    """目标目录快速校验用：只比文件集合与大小，避免把 3 GB 再完整读一遍。"""
    result = {}
    for path in root.rglob("*"):
        if not path.is_file():
            continue
        relative = path.relative_to(root)
        if skip_webview and WEBVIEW_DIR in relative.parts:
            continue
        result[relative.as_posix()] = path.stat().st_size
    return result


def copy_data(source_data, target_data):
    """复制 data；只有 webview 缓存允许因占用跳过，其他文件失败必须报错。"""
    target_data.mkdir(parents=True, exist_ok=True)
    skipped = []
    for directory, _dirnames, filenames in os.walk(source_data):
        source_dir = Path(directory)
        relative_dir = source_dir.relative_to(source_data)
        (target_data / relative_dir).mkdir(parents=True, exist_ok=True)
        for name in filenames:
            source = source_dir / name
            relative = source.relative_to(source_data)
            target = target_data / relative
            try:
                shutil.copy2(source, target)
            except OSError as exc:
                if WEBVIEW_DIR in relative.parts:
                    skipped.append(relative.as_posix())
                    continue
                raise RuntimeError(f"复制数据失败：{relative}：{exc}") from exc
    return skipped


def copy_data_verified(source_data, target_data, expected):
    skipped = copy_data(source_data, target_data)
    actual = sized_manifest(target_data)
    if actual != {name: info["size"] for name, info in expected.items()}:
        missing = sorted(set(expected) - set(actual))
        extra = sorted(set(actual) - set(expected))
        changed = sorted(name for name in set(expected) & set(actual)
                         if expected[name]["size"] != actual[name])
        raise RuntimeError(f"迁移后 data 与源不一致：缺失={missing[:3]} 多出={extra[:3]} 大小变化={changed[:3]}")
    return skipped


def current_source(rc):
    """定位当前在用、带数据的包：运行进程 → 快捷方式 → 扫描有 library.redb 的包。"""
    running = rc.processes()
    paths = {Path(p["ExecutablePath"]).parent for p in running}
    if len(paths) > 1:
        raise RuntimeError("多个播放器在运行，请先关闭测试实例")
    candidates = []
    if paths:
        candidates.append(next(iter(paths)))
    shortcut_target = rc.shortcut().get("target")
    if shortcut_target:
        candidates.append(Path(shortcut_target).parent)
    scanned = [p for p in RELEASE_ROOT.iterdir()
               if p.is_dir() and PATTERN.fullmatch(p.name)]
    candidates += scanned
    for path in candidates:
        if (path / "data/library.redb").is_file():
            return path, running
    raise RuntimeError("没找到带数据的在用包，无法迁移")


def audit_snapshot(pkg, rc, stamp, mappings=None):
    out = ROOT / "artifacts" / f"dev-audit-{stamp}.json"
    out.parent.mkdir(parents=True, exist_ok=True)
    rc.audit(pkg / "Sonora.exe", pkg / "data", out, mappings)
    data = json.loads(out.read_text("utf-8"))
    out.unlink(missing_ok=True)
    return data


def rolling_backup(source, version, stamp, expected):
    """先写新备份并逐文件校验，转正后才删旧备份；只动本脚本自己的 回滚-*。"""
    BACKUP_ROOT.mkdir(parents=True, exist_ok=True)
    tmp = BACKUP_ROOT / f".tmp-{stamp}"
    final = BACKUP_ROOT / f"回滚-{version}-{stamp}"
    if tmp.exists():
        force_rmtree(tmp)
    if final.exists():
        raise RuntimeError(f"备份目录已存在：{final}")
    tmp.mkdir()
    copy_data(source / "data", tmp / "data")
    actual = hashed_manifest(tmp / "data")
    if actual != expected:
        force_rmtree(tmp)
        missing = sorted(set(expected) - set(actual))
        changed = sorted(name for name in set(expected) & set(actual)
                         if expected[name]["sha256"] != actual[name]["sha256"])
        raise RuntimeError(f"备份校验失败：缺失={missing[:3]} 哈希变化={changed[:3]}")
    tmp.rename(final)
    for old in BACKUP_ROOT.iterdir():
        if old == final:
            continue
        if old.is_dir() and (old.name.startswith("回滚-") or old.name.startswith(".tmp-")):
            force_rmtree(old)
    return final


def make_clean_portable(version, stamp):
    """生成 data 为空的干净便携目录；不再顺手生成随后就要删掉的 ZIP。"""
    target = RELEASE_ROOT / f"Sonora-{version}-listening-{stamp}-portable"
    package_python = ROOT / "tools/qkkdecrypt/.venv/Scripts/python.exe"
    if not package_python.is_file():
        raise RuntimeError("缺少 tools/qkkdecrypt/.venv；系统 Python 会缺 frida 元数据并留下半成品，请先构建解密后台")
    run([package_python, ROOT / "scripts/package-decrypt-portable.py", target, "--listening", "--no-archives"])
    return target


def verify_versions():
    package = json.loads((ROOT / "package.json").read_text("utf-8"))["version"]
    cargo = re.search(r'(?m)^version\s*=\s*"([^"]+)"', (ROOT / "src-tauri/Cargo.toml").read_text("utf-8"))
    tauri = json.loads((ROOT / "src-tauri/tauri.conf.json").read_text("utf-8"))["version"]
    notes = re.search(r'(?m)^\s*version:\s*"([^"]+)"', (ROOT / "app/js/release-notes.js").read_text("utf-8"))
    values = {"package.json": package, "Cargo.toml": cargo.group(1) if cargo else None,
              "tauri.conf.json": tauri, "release-notes.js": notes.group(1) if notes else None}
    if len(set(values.values())) != 1 or None in values.values():
        raise RuntimeError(f"版本四处不一致：{values}")
    return package


def newest_source_mtime():
    paths = [ROOT / "package.json", ROOT / "src-tauri/Cargo.toml", ROOT / "src-tauri/tauri.conf.json"]
    for base in (ROOT / "app", ROOT / "src-tauri/src", ROOT / "src-tauri/capabilities"):
        if base.is_dir():
            paths.extend(path for path in base.rglob("*") if path.is_file())
    return max(path.stat().st_mtime for path in paths)


def ensure_release_fresh():
    exe = ROOT / "src-tauri/target/release/Sonora.exe"
    if not exe.is_file():
        raise RuntimeError("找不到 release EXE，请先完整编译一次")
    if newest_source_mtime() > exe.stat().st_mtime + 1:
        raise RuntimeError("release EXE 早于当前源码：--no-build 会把旧程序打进 dev 包；请去掉 --no-build 重新编译")


def build_release():
    BUILD_LOG.parent.mkdir(parents=True, exist_ok=True)
    print(f"编译 release（日志：{BUILD_LOG}）…", flush=True)
    with BUILD_LOG.open("w", encoding="utf-8", errors="replace") as log:
        for command in (
            ["node", "scripts/stage-frontend.mjs"],
            ["cargo", "+1.97.1", "build", "--offline", "--release",
             "--manifest-path", str(ROOT / "src-tauri" / "Cargo.toml")],
        ):
            process = subprocess.run([str(part) for part in command], cwd=ROOT,
                                     stdout=log, stderr=subprocess.STDOUT, check=False)
            if process.returncode:
                tail = BUILD_LOG.read_text("utf-8", errors="replace")[-5000:]
                raise RuntimeError(f"编译失败（{command[0]}，退出码 {process.returncode}）：\n{tail}")


def stop_running(rc, running):
    print("正常退出当前播放器 …", flush=True)
    try:
        rc.stop(running)
        return
    except RuntimeError:
        # 调试实例常收进托盘、没有可见窗口，正常关窗方式会超时。
        print("正常关窗未退出，强制结束调试实例 …", flush=True)
    for item in running:
        subprocess.run(["taskkill", "/PID", str(item["ProcessId"]), "/F"],
                       capture_output=True, check=False)
    deadline = time.monotonic() + 15
    while rc.processes() and time.monotonic() < deadline:
        time.sleep(.3)
    if rc.processes():
        raise RuntimeError("播放器进程仍无法结束，已保留旧版本和备份")


def retire_old(target, keep, rc, source):
    """只在新包、快捷方式和 dev 更新包都通过后清理；运行中/带其他资料的目录永远不删。"""
    running_paths = {Path(p["ExecutablePath"]).parent.resolve() for p in release_processes(rc)}
    keep = {path.resolve() for path in keep}
    target = Path(target).resolve()
    source = Path(source).resolve()
    removed = []
    for path in RELEASE_ROOT.iterdir():
        if path.is_dir() and PATTERN.fullmatch(path.name) and path.resolve() != target:
            if path.resolve() in running_paths:
                raise RuntimeError(f"拒绝删除正在运行的旧版本：{path}")
            # 当前在用包的数据已经完整备份；其他便携目录若还带用户资料，宁可停下也不静默删除。
            if path.resolve() != source and (path / "data/library.redb").is_file():
                raise RuntimeError(f"发现另一个带用户资料的旧版本，拒绝自动删除：{path.name}；请确认无用后手动移除")
            force_rmtree(path)
            removed.append(path.name)
        elif path.is_file() and path.name.startswith("Sonora-") and "-source.zip" not in path.name \
                and ("-portable.zip" in path.name or ".sonora-update.zip" in path.name):
            if path.resolve() in keep:
                continue
            path.unlink(missing_ok=True)
            removed.append(path.name)
    return removed


def release_processes(rc):
    # 显式传入模块，既方便单测替换，也避免在函数里依赖可变的模块级全局。
    return rc.processes()


def main():
    configure_console()
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--no-build", action="store_true", help="不重新编译，用现有 release exe")
    parser.add_argument("--start", action="store_true", help="结束后启动新版（默认只更新快捷方式）")
    parser.add_argument("--no-version-check", action="store_true", help="跳过库快照一致性校验")
    parser.add_argument("--dry-run", action="store_true", help="只检查环境和打印计划，不改文件")
    args = parser.parse_args()

    version = verify_versions()
    rc = load_module("release_current", "release-current.py")
    updater = load_module("package_local_update", "package-local-update.py")
    stamp = dt.datetime.now().strftime("%Y%m%d%H%M%S")

    # dry-run 只做环境检查；没有显式 --no-build 也不编译，避免“检查一下”却跑十几分钟。
    if args.dry_run:
        try:
            ensure_release_fresh()
            print("release EXE 与源码一致", flush=True)
        except RuntimeError as exc:
            print(f"[dry-run] 注意：{exc}", flush=True)
    elif args.no_build:
        ensure_release_fresh()
    else:
        build_release()

    source, running = current_source(rc)
    target = RELEASE_ROOT / f"Sonora-{version}-listening-{stamp}-portable"
    backup = BACKUP_ROOT / f"回滚-{version}-{stamp}"
    print(f"在用包: {source.name}", flush=True)
    print(f"新包: {target.name}", flush=True)
    print(f"备份: {backup.name}", flush=True)
    if args.dry_run:
        print("dry-run：环境检查通过，未改任何文件。", flush=True)
        return

    target = make_clean_portable(version, stamp)
    if running:
        stop_running(rc, running)

    before = None if args.no_version_check else audit_snapshot(source, rc, stamp + "-before")
    if before is not None:
        before = before["snapshot"]
    expected = hashed_manifest(source / "data")
    print("保存数据备份（滚动单备份）…", flush=True)
    backup = rolling_backup(source, version, stamp, expected)
    print(f"备份: {backup.name}", flush=True)

    print("迁移数据 …", flush=True)
    skipped = copy_data_verified(source / "data", target / "data", expected)
    if skipped:
        print(f"跳过 {len(skipped)} 个被占用的 webview 缓存文件（可重建）", flush=True)

    # 数据里的绝对路径必须从旧目录迁到新目录；audit 带 mappings 会在库里原地改写。
    mappings = [(str(source), str(target))]
    mapping_file = ROOT / "artifacts" / f"dev-mapping-{stamp}.json"
    mapping_file.parent.mkdir(parents=True, exist_ok=True)
    mapping_file.write_text(json.dumps(mappings, ensure_ascii=False), encoding="utf-8")
    after = audit_snapshot(target, rc, stamp + "-after", mapping_file)["snapshot"]
    mapping_file.unlink(missing_ok=True)
    if before is not None:
        wanted = rc.relocate(before, mappings)
        if after != wanted:
            raise RuntimeError("库快照不一致：迁移后的路径/曲目/歌单与预期不符；旧版本和备份都还在")
        rc.assert_detached(after, [source])
        preserved = [key for key, track in before["tracks"].items() if Path(track["path"]).is_file()]
        if any(not Path(after["tracks"][key]["path"]).is_file() for key in preserved):
            raise RuntimeError("迁移前可用的歌曲在迁移后不可用；旧版本和备份都还在")
        print(f"库校验通过：{len(after['tracks'])} 曲目 / "
              f"{len(after['playlists'])} 歌单 / "
              f"{after.get('available_tracks')} 可用", flush=True)

    print("更新开始菜单快捷方式 …", flush=True)
    shortcut = rc.shortcut(target / "Sonora.exe")
    if Path(shortcut.get("target", "")) != target / "Sonora.exe":
        raise RuntimeError(f"快捷方式未指向新版本：{shortcut.get('target')}")

    print("生成规范 dev 更新包 …", flush=True)
    dev_zip = RELEASE_ROOT / f"Sonora-{version}-dev.sonora-update.zip"
    for path in (dev_zip, Path(str(dev_zip) + ".sha256")):
        path.unlink(missing_ok=True)
    result = updater.package(target, dev_zip, version=version, dev=True)

    print("清理过往版本 …", flush=True)
    removed = retire_old(target, {dev_zip, Path(str(dev_zip) + ".sha256")}, rc, source)

    if args.start:
        print("启动新版 …", flush=True)
        env = os.environ.copy()
        for key in ("SONORA_DATA_DIR", "WEBVIEW2_USER_DATA_FOLDER", "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"):
            env.pop(key, None)
        subprocess.Popen([str(target / "Sonora.exe")], cwd=target, env=env,
                         creationflags=subprocess.CREATE_NO_WINDOW)

    report = {
        "version": version, "dev": True,
        "current": str(target), "backup": str(backup),
        "removed": removed,
        "update_zip": result["path"], "sha256": result["sha256"],
        "files": result["files"], "bytes": result["bytes"],
    }
    report_path = ROOT / "artifacts" / "dev-update-report.json"
    report_path.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False, indent=2), flush=True)


if __name__ == "__main__":
    main()
