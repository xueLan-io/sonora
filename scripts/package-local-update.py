"""Create a full runtime-only offline update ZIP, with no personal data."""
from pathlib import Path
import hashlib
import json
import zipfile
import argparse
import importlib.util

RUNTIME = {"Sonora.exe", "portable.flag", "qkkdecrypt", "qkkdecrypt-source.zip", "docs", "使用说明.txt", "licenses", "media", "THIRD-PARTY-NOTICES.md"}
# 对应源码 ZIP 不随任何分发件：便携包已外置，更新包同样排除，包内只留 SOURCES-EXTERNAL.md 指路。
# 漏掉这里会让更新包比便携包多背 81 MB，且与「源码改由发行附件提供」的声明矛盾。
EXTERNAL_SOURCES = {"FFmpeg-corresponding-source.zip", "Video-corresponding-source.zip"}
ROOT = Path(__file__).resolve().parents[1]

# 更新对话框里给用户看的一句话，一句话讲清这版变了什么；不写实现细节。
RELEASE_NOTES = {
    "0.7.1": "作为默认应用打开音乐 / 视频时改用精简窗，关闭即退出后台；新增聆听健康提醒、提示条手动关闭、"
             "罗马音副轨、曲目响度分析、AutoEq 设备曲线与声纹整理；精简窗全屏改为窗口铺满，修复全屏后鼠标唤不回。"
             "完整清单见 CHANGELOG。",
    "0.6.0": "壁纸新增 Wallpaper Engine 场景实时渲染；均衡器接上按机型校正的设备曲线并自动匹配；"
             "独占输出重写，只在播放前和换设备时决定；歌词跟句重写，右键菜单与新手引导重做；"
             "新增托盘快捷面板、版本更新页与歌单分享导出。完整清单见 CHANGELOG。",
}

def package(directory: Path, output: Path, version=None, dev=False):
    directory = directory.resolve(strict=True)
    spec = importlib.util.spec_from_file_location("verify_media", ROOT / "scripts/verify-media.py")
    checker = importlib.util.module_from_spec(spec); spec.loader.exec_module(checker)
    checker.verify(directory / "media", sources=False)
    video_spec = importlib.util.spec_from_file_location("verify_video", ROOT / "scripts/verify-video.py")
    video_checker = importlib.util.module_from_spec(video_spec); video_spec.loader.exec_module(video_checker)
    video_checker.verify(directory / "media", sources=False)
    if output.exists(): raise RuntimeError("Refusing to overwrite an existing update package")
    version = version or json.loads((ROOT / "package.json").read_text("utf-8"))["version"]
    files = []
    runtime_paths = []
    for name in sorted(RUNTIME):
        entry = directory / name
        if entry.is_symlink() or (entry.exists() and getattr(entry.lstat(), "st_file_attributes", 0) & 0x400): raise RuntimeError("Runtime link not allowed")
        if entry.is_file(): runtime_paths.append(entry)
        elif entry.is_dir(): runtime_paths.extend(entry.rglob("*"))
    for path in sorted(runtime_paths):
        relative = path.relative_to(directory)
        if relative.parts[0] not in RUNTIME: continue
        if relative.name in EXTERNAL_SOURCES: continue
        if path.is_symlink() or (getattr(path.lstat(), "st_file_attributes", 0) & 0x400): raise RuntimeError("Runtime symlink not allowed")
        if path.is_file(): files.append({"path": relative.as_posix(), "size": path.stat().st_size, "sha256": hashlib.sha256(path.read_bytes()).hexdigest()})
    assert any(f["path"] == "Sonora.exe" for f in files)
    assert any(f["path"] == "portable.flag" for f in files)
    notes = RELEASE_NOTES.get(version, "详见仓库 CHANGELOG。改版本时同步更新本文件里的 RELEASE_NOTES。")
    manifest = {"schema": 1, "product": "Sonora", "platform": "windows-x86_64", "version": version, "min_version": "0.5.0",
                "notes": notes, "files": files, "dev": bool(dev)}
    with zipfile.ZipFile(output, "x", zipfile.ZIP_DEFLATED, compresslevel=6, strict_timestamps=False) as z:
        z.writestr("sonora-update.json", json.dumps(manifest, ensure_ascii=False, indent=2))
        for f in files: z.write(directory / f["path"], "payload/" + f["path"])
    with zipfile.ZipFile(output) as z:
        assert z.testzip() is None
        assert all(name=="sonora-update.json" or name.split('/')[1] in RUNTIME for name in z.namelist())
    digest = hashlib.sha256(output.read_bytes()).hexdigest()
    Path(str(output)+".sha256").write_text(f"{digest}  {output.name}\n", encoding="utf-8")
    return {"path":str(output),"sha256":digest,"files":len(files),"bytes":output.stat().st_size}

if __name__ == "__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path);parser.add_argument("output", type=Path)
    parser.add_argument("--dev", action="store_true", help="调试包：允许同版本重装（默认正式包，必须高于当前版本）")
    args=parser.parse_args();print(json.dumps(package(args.directory,args.output,dev=args.dev),ensure_ascii=False))
