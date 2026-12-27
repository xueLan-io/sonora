"""Package a fresh Sonora portable build; never copy a user's data profile."""
from pathlib import Path
import hashlib
import importlib.metadata as metadata
import json
import shutil
import sys
import zipfile

root = Path(__file__).resolve().parents[1]
destination = Path(sys.argv[1]).resolve()
playback_candidate = "--playback" in sys.argv[2:]
listening_release = "--listening" in sys.argv[2:]
wasapi_candidate = "--wasapi-candidate" in sys.argv[2:]
# dev-update 只要干净目录：跳过随后会被丢弃的便携 ZIP 和自动更新包，省一次 100 MB 级重复打包。
no_archives = "--no-archives" in sys.argv[2:]
version = json.loads((root / "package.json").read_text("utf-8"))["version"]
import importlib.util
media_spec = importlib.util.spec_from_file_location("verify_media", root / "scripts/verify-media.py")
media_checker = importlib.util.module_from_spec(media_spec); media_spec.loader.exec_module(media_checker)
media_manifest = media_checker.verify(root / "tools/media")
video_spec = importlib.util.spec_from_file_location("verify_video", root / "scripts/verify-video.py")
video_checker = importlib.util.module_from_spec(video_spec); video_spec.loader.exec_module(video_checker)
video_manifest = video_checker.verify(root / "tools/video")
if destination.exists() or Path(str(destination) + ".zip").exists():
    raise SystemExit("Refusing to overwrite an existing delivery")
runtime = root / "tools/qkkdecrypt/dist/qkkdecrypt"
# 解密后台是外置组件：源码不在仓库（fresh clone）或未构建时跳过打包，
# 发布包不带解密功能，运行时相关入口自行降级提示。
decrypt_available = (runtime / "qkkdecrypt.exe").is_file()
if not decrypt_available:
    print("解密后台未构建（外置组件，源码随源单独分发）；发布包将不含解密功能。", flush=True)
if not decrypt_available and not (listening_release or playback_candidate or wasapi_candidate):
    raise SystemExit("音乐解密集成版需要已构建的解密后台；请随源获取 qkkdecrypt 后运行 npm run decrypt:build")
destination.mkdir()
shutil.copy2(root / "src-tauri/target/release/sonora.exe", destination / "Sonora.exe")
if decrypt_available:
    shutil.copytree(runtime, destination / "qkkdecrypt")
# 外置扩展插件（在线歌词/封面源等，ABI v2）：宿主扫描 exe 目录 plugins/*.dll。
# 构建产物在仓库外的 sonora-extras-release/；缺席时跳过（fresh clone 无插件属正常）。
plugin_dll = root.parent / "sonora-extras-release/sonora_plugins.dll"
if plugin_dll.is_file():
    (destination / "plugins").mkdir()
    shutil.copy2(plugin_dll, destination / "plugins" / plugin_dll.name)
    checksum = root.parent / "sonora-extras-release/sonora_plugins.dll.sha256"
    if checksum.is_file(): shutil.copy2(checksum, destination / "plugins" / checksum.name)
else:
    print("扩展插件未构建（sonora-extras-release/sonora_plugins.dll 缺席）；发布包将不含插件。", flush=True)
(destination / "data").mkdir()
(destination / "portable.flag").write_text("Sonora portable data directory\n", encoding="utf-8")
shutil.copy2(root / "app/THIRD-PARTY-NOTICES.md", destination / "THIRD-PARTY-NOTICES.md")
shutil.copytree(root / "artifacts/licenses", destination / "licenses")
(destination / "media").mkdir()
# 两个「对应源码」zip（合计约 81 MB）不再随包分发：校验仍在上面按 tools/ 目录完整做过，
# 这里只跳过拷贝，源码改由同版本的发行附件提供，包内留 SOURCES-EXTERNAL.md 指路。
external_sources = {"FFmpeg-corresponding-source.zip", "Video-corresponding-source.zip"}
for name in [*media_manifest["files"], "media-manifest.json"]:
    if name in external_sources: continue
    shutil.copy2(root / "tools/media" / name, destination / "media" / name)
for name in [*video_manifest["files"], "video-manifest.json"]:
    if name in external_sources: continue
    shutil.copy2(root / "tools/video" / name, destination / "media" / name)
(destination / "media/SOURCES-EXTERNAL.md").write_text(
    "# 对应源码单独分发\n\n"
    f"Sonora {version} 的 FFmpeg 与 libmpv 完整对应源码不再放进便携包（两个 zip 合计约 81 MB），\n"
    "改随同版本发行附件提供，文件名与校验值如下：\n\n"
    f"- `Sonora-{version}-ffmpeg-source.zip`\n"
    f"- `Sonora-{version}-libmpv-source.zip`\n\n"
    f"各自的 `.sha256` 与附件同目录。本包内仍保留二进制、许可证与构建记录：\n"
    "`media/media-manifest.json`、`media/video-manifest.json` 记录了每个文件的 sha256；\n"
    "`media/SOURCE-AVAILABILITY.md`、`media/VIDEO-SOURCE-AVAILABILITY.md` 说明获取与重建方式。\n"
    "按 GPL / LGPL 要求，任何人可从发行页取得完整对应源码并重建出校验值一致的二进制。\n",
    encoding="utf-8")
licenses = destination / "qkkdecrypt/licenses"
third_party = []
if decrypt_available:
    licenses.mkdir()
    for name in ("frida", "mutagen", "ncmdump-py", "Pillow", "pycryptodome", "rich", "markdown-it-py", "mdurl", "pygments", "standard-imghdr"):
        distribution = metadata.distribution(name)
        info = distribution.metadata
        third_party.append({"name": name, "version": distribution.version, "license": info.get("License-Expression") or info.get("License"),
                            "homepage": info.get("Home-page"), "project_urls": info.get_all("Project-URL") or []})
        for file in distribution.files or []:
            if ("license" in str(file).lower() or "copying" in str(file).lower()) and ".dist-info" in str(file):
                source = Path(distribution.locate_file(file))
                if source.is_file():
                    target = licenses / name / Path(file).name
                    target.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copy2(source, target)
    python_license = Path(sys.base_prefix) / "LICENSE.txt"
    if python_license.is_file(): shutil.copy2(python_license, licenses / "Python-LICENSE.txt")
    (licenses / "DEPENDENCIES.json").write_text(json.dumps(third_party, indent=2), encoding="utf-8")
    shutil.copy2(root / "tools/qkkdecrypt/vendor/LICENSE", destination / "qkkdecrypt/LICENSE-GPLv3.txt")
    shutil.copy2(root / "tools/qkkdecrypt/NOTICE.md", destination / "qkkdecrypt/NOTICE.md")
    with zipfile.ZipFile(destination / "qkkdecrypt-source.zip", "w", zipfile.ZIP_DEFLATED, compresslevel=6, strict_timestamps=False) as archive:
        for path in (root / "tools/qkkdecrypt").rglob("*"):
            parts = path.relative_to(root / "tools/qkkdecrypt").parts
            if path.is_file() and not any(part in {".venv", "build", "dist", "__pycache__"} for part in parts):
                archive.write(path, path.relative_to(root).as_posix())
        for name in ("scripts/build-decrypt.mjs", "scripts/vendor-qkkdecrypt.py", "scripts/qa-decrypt.py", "scripts/package-decrypt-portable.py"):
            archive.write(root / name, name)
decrypt_note = ("请保留完整 qkkdecrypt 文件夹。源码、许可证见 qkkdecrypt-source.zip 和 qkkdecrypt/licenses。\n"
                if decrypt_available else
                "本包不含音乐解密后台（外置组件随源单独分发）；解密入口会提示如何获取完整发行版。\n")
decrypt_line = ("解密、封面补全、歌词、队列与续播功能保留。重启恢复队列和位置，保持暂停。\n"
                if decrypt_available else
                "封面补全、歌词、队列与续播功能保留；本包不含音乐解密后台。重启恢复队列和位置，保持暂停。\n")
(destination / "使用说明.txt").write_text((
    f"Sonora {version} 视频播放与音乐体验版\n\n双击 Sonora.exe 运行，无需安装。\n"
    "展开播放页后，从右上角“背景模式”切换封面、大字、唱片、彩胶、光晕、信笺。\n"
    "常用播放/音量/收藏/桌面歌词/队列直接保留；播放栏“更多”收纳低频操作。\n"
    "“更多 → 播放工具”分为循环、速度、定时、定位四页；“声音与输出”切换设备。\n" +
    decrypt_line +
    "本分发 ZIP 的 data 为空。源码中 npm run release:current 自动备份现用资料、迁移路径、\n"
    "更新开始菜单并验证启动后再清理旧版；个人数据备份保存在版本目录外。\n" +
    decrypt_note +
    "参考还原程度需用户视觉验收；物理设备拔插、多屏/DPI、长时间日用仍需实际验证。\n"
    if listening_release else
    "Sonora 0.4.0 播放体验专项候选版\n\n双击 Sonora.exe 运行，无需安装。\n"
    "播放栏“工具”：AB、变速、睡眠定时、播完当前/队列暂停、时间跳转。\n"
    "播放队列：实际随机顺序、拖动编排、多选、移到下一首、移除及10秒撤销。\n"
    "“声音”：输出选择与重连；输出丢失会暂停，恢复后请手动继续。\n"
    "“工具 → 后台控制”：关闭到托盘、可配置全局快捷键（默认关闭）。\n"
    "重启恢复上次队列和位置，保持暂停；歌词校准立即保存。\n"
    "本包为独立候选版，真实听感、物理拔插、多显示器/DPI和七天日用待验收。\n"
    "详细实现与验收边界见 docs/播放体验专项实施记录.md。\n"
    "原有音乐解密功能及依赖一并保留，请保留完整 qkkdecrypt 文件夹。\n"
    "本包 data 为空。升级前关闭播放器并备份原 data，再完整复制到此目录；旧版及个人资料未改动。\n"
    "QQKWK 后台源码和许可证见 qkkdecrypt-source.zip、qkkdecrypt/NOTICE.md、qkkdecrypt/licenses。\n"
    if playback_candidate else
    "Sonora 0.4.0 音乐解密集成版\n\n双击 Sonora.exe，在音乐库右上角“导入音乐 → 音乐解密”打开 GUI。\n"
    "可选择文件/文件夹、输出位置、仅解密或自动入库，并查看进度、取消、重试和完整报告。\n"
    "缺少封面时，在歌曲右键菜单或播放页更多菜单选择“补全 / 更换封面”，可搜索后选择或使用本地图片。\n"
    "QQ / 酷我需要对应客户端运行并登录；KGG 可能需要本机酷狗缓存。实际支持受客户端版本影响。\n"
    "请保留完整 qkkdecrypt 文件夹，用户电脑无需安装 Python。后台保留原音频，不转码。\n"
    "原文件保留，默认结果保存在 data/decrypted。报告在 data/decrypt-reports。\n"
    "本包 data 为空。升级前关闭播放器并备份原 data，再完整复制到此目录；旧版及个人资料未改动。\n"
    "QQKWK 后台源码和许可证见 qkkdecrypt-source.zip、qkkdecrypt/NOTICE.md、qkkdecrypt/licenses。\n"), encoding="utf-8-sig")
with (destination / "使用说明.txt").open("a", encoding="utf-8") as guide:
    guide.write("\n桌面歌词：鼠标移入显示顶部细工具条，移出只保留文字；锁定位置后仍可点击锁解锁。\n"
                "点击穿透后按 Ctrl+Alt+L 恢复（可在后台按键设置中更换），或右键托盘解除穿透 / 解锁。\n"
                "工具条的样式按钮打开独立配色窗，支持纯色、三色渐变、翻译色、描边与阴影，自动保存。\n")
    guide.write("\n0.5.0 新增入口\n设置 → 更新与集成：首次可选注册 Windows 打开方式；以后导入 .sonora-update.zip 原地更新，无需重复注册。\n"
        "设置 → 格式与帮助：搜索格式、查看指南和第三方版权。media 为随包兼容组件，不能只复制 EXE。\n"
        "视频由随包独立内核直接播放，支持音轨和字幕选择；请保留完整 media 目录。\n"
        "更新在退出后备份 data 与旧程序；安装或启动失败会回退。备份在 .sonora-backups。\n"
        "首次从旧版升级请使用完整便携包；0.5.0 起才有应用内更新入口，同版本更新包会被拒绝。\n")
    guide.write("\nFFmpeg 已改为固定源码自行构建。完整对应源码、依赖、许可证、构建脚本和版本记录\n"
                f"随同版本发行附件 Sonora-{version}-ffmpeg-source.zip 提供；说明见 media/SOURCE-AVAILABILITY.md 与 media/SOURCES-EXTERNAL.md。\n")
    guide.write("\n视频播放器：主题控制条、空格暂停、左右跳转、上下调音量、双击全屏。\n"
                "字幕菜单加载 SRT/ASS；MKV 多音轨直接切换。画面菜单调整比例与旋转。\n"
                "切换页面自动进入应用内小窗；歌曲绑定 MV 后可按当前时间双向切换。\n"
                "临时打开的视频只保存私有续播位置，添加文件或扫描入库后才显示在媒体列表与最近播放。\n"
                f"独立 LGPL 视频内核的完整对应源码见发行附件 Sonora-{version}-libmpv-source.zip 与 media/VIDEO-SOURCE-AVAILABILITY.md。\n")
    guide.write("\n0.7.0 新增入口\n"
                "设置 → 音频：卷积校正（导入 WAV 脉冲响应做房间/耳机校正）与声道映射（多声道直通 / 始终立体声）。\n"
                "设置 → 更新与集成 → 存储与恢复：清理缓存，逐项列出体积，删除走系统回收站。\n"
                "原生对话框记住每个入口的上次目录；歌词版本列表每行可删除；提示条自动折叠合并。\n"
                "托盘快捷面板重做为竖版轻面板；应用内更新新增进度窗，阶段与备份位置全程可见。\n"
                "动态壁纸：候选可「不再显示」，已缓存壁纸在预览面板点选切换，支持暂停与毛玻璃调节。\n"
                "在线歌词 / 封面 / 歌手信息依赖随包 plugins/ 文件夹，请保留完整 plugins 目录，勿只复制 EXE。\n")
    guide.write("\n0.7.1 新增入口\n"
                "默认应用精简窗：设置 → 播放可开关「作为默认应用打开时用精简窗」，精简窗左上角房子图标回主窗，关闭即退出后台。\n"
                "聆听健康：设置 → 播放 → 聆听健康（连续聆听提醒 / 高音量保护 / 85% 音量上限）；曲目响度分析也在这一页。\n"
                "双语副轨：设置 → 歌词 → 双语副轨（译文 / 罗马音）；均衡器页新增 AutoEq 型号搜索。\n"
                "提示条可手动关闭，历史面板可清空；精简窗与视频小窗右键不再弹浏览器默认菜单。\n")
if playback_candidate or listening_release:
    (destination / "docs").mkdir()
    for name in ("便携集成与格式扩展计划.md", "便携集成与格式扩展实施记录.md"):
        shutil.copy2(root / "docs" / name, destination / "docs" / name)
    shutil.copy2(root / "docs/FFmpeg受控构建与供源记录.md", destination / "docs/FFmpeg受控构建与供源记录.md")
    for name in ("播放体验专项立项.md", "播放体验专项实施记录.md"):
        shutil.copy2(root / "docs" / name, destination / "docs" / name)
    if listening_release:
        shutil.copy2(root / "docs/桌面歌词长条改造与验收.md", destination / "docs/桌面歌词长条改造与验收.md")
        shutil.copy2(root / "docs/视频播放器重写实施与验收.md", destination / "docs/视频播放器重写实施与验收.md")
        shutil.copy2(root / "docs/14项体验改进实施与验收.md", destination / "docs/14项体验改进实施与验收.md")
        shutil.copy2(root / "docs/背景模式与简洁入口实施记录.md", destination / "docs/背景模式与简洁入口实施记录.md")
        shutil.copy2(root / "docs/界面与切歌修复实施记录.md", destination / "docs/界面与切歌修复实施记录.md")
        shutil.copy2(root / "docs/连续切歌状态停滞修复.md", destination / "docs/连续切歌状态停滞修复.md")
        shutil.copy2(root / "docs/非淡入播放状态同步加固.md", destination / "docs/非淡入播放状态同步加固.md")
archive_path = Path(str(destination) + ".zip")
if wasapi_candidate:
    (destination / "docs").mkdir(exist_ok=True)
    for name in ("WASAPI独占杂音修复计划.md", "WASAPI独占杂音修复实施记录.md"):
        shutil.copy2(root / "docs" / name, destination / "docs" / name)
    guide = destination / "使用说明.txt"
    guide.write_text(
        f"Sonora {version} WASAPI 独占修复候选版（待实机试听验收）\n\n"
        "本包使用独立空 data，不迁移或覆盖正式播放器资料。请先正常退出原播放器，再运行候选版。\n"
        "保持 48 kHz 立体声；加入音频线程调度、格式协商、完整帧读取和失败恢复。\n"
        "设置 → 声音与输出可查看实际模式、重新连接；设备与声道诊断含会话指标。\n"
        "代码与离线测试通过不代表杂音已消失。根因、实际声卡表现与30分钟试听仍待验收。\n"
        "本次未替换正式版、未迁移资料、未调整开始菜单。详细记录见 docs/WASAPI独占杂音修复实施记录.md。\n\n"
        + guide.read_text(encoding="utf-8-sig"), encoding="utf-8-sig")
if no_archives:
    print(json.dumps({"directory": str(destination),
                      "exe_sha256": hashlib.sha256((destination / "Sonora.exe").read_bytes()).hexdigest(),
                      "archives": False}, ensure_ascii=False))
else:
    with zipfile.ZipFile(archive_path, "w", zipfile.ZIP_DEFLATED, compresslevel=6, strict_timestamps=False) as archive:
        for path in destination.rglob("*"):
            if path.is_file(): archive.write(path, (Path(destination.name) / path.relative_to(destination)).as_posix())
        archive.writestr(destination.name + "/data/", "")
    with zipfile.ZipFile(archive_path) as archive:
        assert archive.testzip() is None
        assert all("/data/" not in name or name.endswith("/data/") for name in archive.namelist())
    checksum = hashlib.file_digest(archive_path.open("rb"), "sha256").hexdigest()
    Path(str(archive_path) + ".sha256").write_text(f"{checksum}  {archive_path.name}\n", encoding="utf-8")
    print(json.dumps({"directory": str(destination), "zip":str(archive_path), "sha256": checksum,
                      "zip_bytes":archive_path.stat().st_size, "exe_sha256":hashlib.sha256((destination / "Sonora.exe").read_bytes()).hexdigest()}, ensure_ascii=False))
    import importlib.util
    spec = importlib.util.spec_from_file_location("local_update_package", root / "scripts/package-local-update.py")
    module = importlib.util.module_from_spec(spec); spec.loader.exec_module(module)
    update_path = destination.parent / (destination.name.removesuffix("-portable") + ".sonora-update.zip")
    print(json.dumps(module.package(destination, update_path), ensure_ascii=False))
