"""Verify runtime/source correspondence before packaging (Python standard library)."""
from pathlib import Path, PurePosixPath
import argparse
import hashlib
import json
import zipfile

ROOT = Path(__file__).resolve().parents[1]
EXTERNAL_SOURCE = "FFmpeg-corresponding-source.zip"

def digest(data):
    return hashlib.sha256(data).hexdigest()

def verify_source(path):
    with zipfile.ZipFile(path) as z:
        names = z.namelist()
        if len(set(names)) != len(names): raise RuntimeError("Duplicate source ZIP entries")
        if any(PurePosixPath(n).is_absolute() or ".." in PurePosixPath(n).parts or "\\" in n for n in names):
            raise RuntimeError("Unsafe source ZIP entry")
        manifest = json.loads(z.read("source-manifest.json"))
        if set(names) != set(manifest["files"]) | {"source-manifest.json"}:
            raise RuntimeError("Source manifest file set mismatch")
        for name, expected in manifest["files"].items():
            if digest(z.read(name)) != expected: raise RuntimeError("Source hash mismatch: " + name)
        lock = json.loads(z.read("tools/media-build/sources.lock.json"))
        if {s["name"] for s in lock if s["name"] != "MSYS2 build environment"} != {"FFmpeg", "x264", "dav1d"}:
            raise RuntimeError("Controlled dependency source set mismatch")
        for source in lock:
            if source["name"] == "MSYS2 build environment": continue
            name = "tools/media-build/downloads/" + source["archive"]
            if name not in manifest["files"] or digest(z.read(name)) != source["sha256"]:
                raise RuntimeError("Missing or stale corresponding source: " + name)
        for name in ("scripts/build-media.py", "scripts/bootstrap-media-toolchain.py", "tools/media-build/build.sh", "tools/media-build/README.md", "tools/media-build/PATCHES.md", "tools/media-build/records/toolchain.txt", "tools/media-build/records/ffmpeg-config.log"):
            if name not in manifest["files"]: raise RuntimeError("Build material missing: " + name)
        for name in ("FFmpeg-COPYING.GPLv3.txt", "x264-COPYING.txt", "dav1d-COPYING.txt"):
            if "tools/media-build/licenses/" + name not in manifest["files"]:
                raise RuntimeError("Source license missing: " + name)
        return manifest

def verify(directory, sources=True):
    """sources=False 用于校验已打包的 media 目录：对应源码 ZIP 不再随包分发，
    只校验运行时与许可证文件；源码完整性在 tools/media 上单独 verify_source。"""
    directory = Path(directory)
    manifest = json.loads((directory / "media-manifest.json").read_text("utf-8"))
    if manifest["schema"] != 1: raise RuntimeError("Unknown media manifest schema")
    required = {"ffmpeg.exe", "COPYING-GPLv3.txt", "LICENSE-x264.txt", "LICENSE-dav1d.txt", "LICENSE-toolchain-runtime.txt", "BUILD-INFO.txt", "BINARY-SHA256.txt", "SOURCE-AVAILABILITY.md"}
    if sources: required.add(EXTERNAL_SOURCE)
    if not required.issubset(manifest["files"]): raise RuntimeError("Required media/source/license files missing")
    for name, expected in manifest["files"].items():
        if name == EXTERNAL_SOURCE and not sources: continue
        if len(PurePosixPath(name).parts) != 1 or name in (".", "..") or ":" in name or "\\" in name:
            raise RuntimeError("Invalid media manifest path")
        if digest((directory / name).read_bytes()) != expected: raise RuntimeError("Media hash mismatch: " + name)
    if not sources: return manifest
    if not (directory / EXTERNAL_SOURCE).is_file():
        raise RuntimeError("完整校验要求对应源码 ZIP；打包目录请用 sources=False / --runtime-only")
    source = verify_source(directory / EXTERNAL_SOURCE)
    if source["binary_sha256"] != manifest["files"]["ffmpeg.exe"]:
        raise RuntimeError("Corresponding source describes a different binary")
    if (directory / "BINARY-SHA256.txt").read_text("utf-8").split()[0] != source["binary_sha256"]:
        raise RuntimeError("Published binary checksum is stale")
    return manifest

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, nargs="?", default=ROOT / "tools/media")
    parser.add_argument("--source", type=Path)
    parser.add_argument("--runtime-only", action="store_true", help="已打包的 media 目录：不要求对应源码 ZIP")
    args = parser.parse_args()
    result = verify_source(args.source) if args.source else verify(args.directory, sources=not args.runtime_only)
    print(json.dumps({"verified": True, "binary_sha256": result.get("binary_sha256", result.get("files", {}).get("ffmpeg.exe")), "files": len(result["files"])}, indent=2))
