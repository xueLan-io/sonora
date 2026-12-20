"""组装 Slint 正式便携包：exe + portable.flag + 数据 + 媒体运行时 + 图标 + 说明。

用法：
  python scripts/package-slint-portable.py --dest "D:/SONORA 声屿/Sonora-Slint-0.8.0-portable"
  npm run package:slint -- --dest "D:/.../Sonora-Slint-0.8.0-portable"

默认：
  exe   = src-tauri/target/release/Sonora-Slint.exe
  data  = ../slint-test-data（正式资料目录，已由 0.7.0 数据迁移而来）
  media = 最新的 ../Sonora-*-portable/media（ffmpeg.exe + libmpv-2.dll）
"""
from pathlib import Path
import argparse
import hashlib
import shutil
import sys
import zipfile

ROOT = Path(__file__).resolve().parents[1]


def latest_media():
    candidates = sorted(
        (p / "media" for p in ROOT.parent.glob("Sonora-*-portable") if (p / "media").is_dir()),
        key=lambda p: p.stat().st_mtime,
        reverse=True,
    )
    return candidates[0] if candidates else None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dest", required=True)
    ap.add_argument("--exe")
    ap.add_argument("--data")
    ap.add_argument("--media")
    ap.add_argument("--no-archives", action="store_true")
    args = ap.parse_args()

    exe = Path(args.exe).resolve() if args.exe else ROOT / "src-tauri/target/release/Sonora-Slint.exe"
    if not exe.is_file():
        raise SystemExit(f"找不到 {exe}，先跑 npm run build:slint")
    data = Path(args.data).resolve() if args.data else ROOT.parent / "slint-test-data"
    media = Path(args.media).resolve() if args.media else latest_media()
    dest = Path(args.dest).resolve()
    if dest.exists() or Path(str(dest) + ".zip").exists():
        raise SystemExit("目标已存在，拒绝覆盖")
    if not data.is_dir():
        raise SystemExit(f"找不到数据目录 {data}")
    if media is None or not media.is_dir():
        raise SystemExit("找不到 media 运行时（ffmpeg.exe / libmpv-2.dll）")

    dest.mkdir(parents=True)
    shutil.copy2(exe, dest / "Sonora-Slint.exe")
    # 同一份 ico 已由 build.rs 内嵌进 exe（索引 0，供文件关联/任务栏）；
    # 再随包放一份，便于建快捷方式、改「打开方式」图标时直接选用。
    brand_icon = ROOT / "slint-app/icons/icon.ico"
    if not brand_icon.is_file():
        raise SystemExit(f"找不到品牌图标 {brand_icon}")
    shutil.copy2(brand_icon, dest / "icon.ico")
    (dest / "portable.flag").write_text("Sonora Slint portable data directory\n", encoding="utf-8")
    # Slint 壳不用 WebView 缓存；排除它和回收站，避免把几百 MB 无效数据打进包里。
    shutil.copytree(data, dest / "data", ignore=shutil.ignore_patterns("webview", ".trash"))
    shutil.copytree(media, dest / "media")

    notices = ROOT / "app/THIRD-PARTY-NOTICES.md"
    if notices.is_file():
        shutil.copy2(notices, dest / "THIRD-PARTY-NOTICES.md")
    licenses = ROOT / "artifacts/licenses"
    if licenses.is_dir():
        shutil.copytree(licenses, dest / "licenses")
    docs = dest / "docs"
    docs.mkdir()
    for name in ("命令化构建与发版.md", "迁移至Slint实施记录.md", "工程清理清单.md"):
        src = ROOT / "docs" / name
        if src.is_file():
            shutil.copy2(src, docs / name)
    (dest / "使用说明.txt").write_text(
        "SONORA 声屿 0.8.0（Slint 正式版）便携包\n\n"
        "1. 双击 Sonora-Slint.exe 启动；数据全部写在同级 data/ 目录，绿色免安装。\n"
        "2. data/ 已包含从 0.7.0 正式版迁移来的曲库、歌单、设置、歌词与封面缓存。\n"
        "3. icon.ico 为品牌图标（同款已内嵌进 exe），可用于快捷方式与文件关联。\n"
        "4. media/ 内含 ffmpeg 与 libmpv，用于视频封面抽帧与视频播放。\n"
        "5. docs/ 为构建与迁移记录，licenses/ 与 THIRD-PARTY-NOTICES.md 为第三方许可。\n",
        encoding="utf-8",
    )

    print(f"便携目录：{dest}")
    if args.no_archives:
        return
    zpath = Path(str(dest) + ".zip")
    with zipfile.ZipFile(zpath, "w", zipfile.ZIP_DEFLATED, compresslevel=6) as z:
        for f in sorted(dest.rglob("*")):
            if f.is_file():
                z.write(f, f.relative_to(dest.parent))
    digest = hashlib.file_digest(zpath.open("rb"), "sha256").hexdigest()
    Path(str(zpath) + ".sha256").write_text(f"{digest}  {zpath.name}\n", encoding="utf-8")
    print(f"ZIP：{zpath}（{zpath.stat().st_size / 1e6:.1f} MB）\nSHA-256：{digest}")


if __name__ == "__main__":
    main()
