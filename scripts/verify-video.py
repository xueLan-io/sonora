"""Reject missing, mismatched or non-controlled video runtimes before distribution."""
from pathlib import Path, PurePosixPath
import argparse
import hashlib
import json
import zipfile

ROOT = Path(__file__).resolve().parents[1]
EXTERNAL_SOURCE = "Video-corresponding-source.zip"


def sha(data):
    return hashlib.sha256(data).hexdigest()


def verify(directory, sources=True):
    """sources=False 用于已打包的 media 目录：对应源码 ZIP 改由发行附件提供。"""
    directory = Path(directory)
    manifest = json.loads((directory / "video-manifest.json").read_text("utf-8"))
    if manifest.get("schema") != 1 or manifest.get("build") != "Sonora-controlled-LGPL":
        raise RuntimeError("Prototype video runtime cannot be distributed")
    required = {"libmpv-2.dll", "Video-COPYING-LGPLv2.1.txt", "Video-LICENSE-toolchain-runtime.txt", "VIDEO-SOURCE-AVAILABILITY.md"}
    if sources:
        required.add(EXTERNAL_SOURCE)
    if not required.issubset(manifest["files"]):
        raise RuntimeError("Video source or license files missing")
    for name, expected in manifest["files"].items():
        if name == EXTERNAL_SOURCE and not sources:
            continue
        if len(PurePosixPath(name).parts) != 1 or name in (".", "..") or ":" in name or "\\" in name:
            raise RuntimeError("Unsafe video manifest path")
        if sha((directory / name).read_bytes()) != expected:
            raise RuntimeError("Video runtime hash mismatch: " + name)
    if manifest["dll_sha256"] != manifest["files"]["libmpv-2.dll"]:
        raise RuntimeError("Video DLL correspondence mismatch")
    if not sources:
        return manifest
    if not (directory / EXTERNAL_SOURCE).is_file():
        raise RuntimeError("完整校验要求对应源码 ZIP；打包目录请用 sources=False / --runtime-only")
    with zipfile.ZipFile(directory / EXTERNAL_SOURCE) as archive:
        names = archive.namelist()
        if len(set(names)) != len(names) or any(PurePosixPath(n).is_absolute() or ".." in PurePosixPath(n).parts or "\\" in n for n in names):
            raise RuntimeError("Unsafe video source ZIP")
        source = json.loads(archive.read("source-manifest.json"))
        if source["binary_sha256"] != manifest["dll_sha256"] or set(names) != set(source["files"]) | {"source-manifest.json"}:
            raise RuntimeError("Video source describes a different DLL or incomplete materials")
        for name, expected in source["files"].items():
            if sha(archive.read(name)) != expected:
                raise RuntimeError("Video source hash mismatch: " + name)
        for name in ("tools/video-build/build.sh", "scripts/build-video.py", "scripts/bootstrap-media-toolchain.py", "tools/video-build/result/toolchain.txt", "tools/video-build/result/ffmpeg-config.log", "tools/video-build/result/pe-imports.txt"):
            if name not in source["files"]:
                raise RuntimeError("Video build material missing: " + name)
        lock = json.loads(archive.read("tools/video-build/sources.lock.json"))
        if {s["name"] for s in lock} != {"mpv", "libplacebo", "libass", "freetype", "harfbuzz", "fribidi", "libiconv"}:
            raise RuntimeError("Video dependency source set mismatch")
        for item in lock:
            if sha(archive.read("tools/video-build/downloads/" + item["archive"])) != item["sha256"]:
                raise RuntimeError("Pinned video source mismatch")
        media = json.loads(archive.read("tools/media-build/sources.lock.json"))
        for item in media:
            if item["name"] in ("FFmpeg", "dav1d") and sha(archive.read("tools/media-build/downloads/" + item["archive"])) != item["sha256"]:
                raise RuntimeError("Pinned video codec source mismatch")
        config = archive.read("tools/video-build/result/ffmpeg-config.h").decode()
        if any(f"#define CONFIG_{key} 0" not in config for key in ("GPL", "NONFREE", "VERSION3")):
            raise RuntimeError("Unexpected video codec license configuration")
        options = {o["name"]: o["value"] for o in json.loads(archive.read("tools/video-build/result/mpv-buildoptions.json"))}
        if options.get("gpl") is not False or options.get("libmpv") is not True:
            raise RuntimeError("Unexpected libmpv license configuration")
        links = json.loads(archive.read("tools/video-build/result/mpv-link.json"))
        link = next(item["command"] for item in links if item["output"] == "libmpv-2.dll").replace("\\", "/")
        if "/prefix/lib/libiconv.a" not in link or "/ucrt64/lib/libiconv.a" in link:
            raise RuntimeError("Video linked an uncontrolled charset library")
    return manifest


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, nargs="?", default=ROOT / "tools/video")
    parser.add_argument("--runtime-only", action="store_true", help="已打包的 media 目录：不要求对应源码 ZIP")
    parsed = parser.parse_args()
    result = verify(parsed.directory, sources=not parsed.runtime_only)
    print(json.dumps({"verified": True, "dll_sha256": result["dll_sha256"], "files": len(result["files"])}))
