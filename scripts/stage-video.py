"""Stage the controlled LGPL DLL together with complete rebuild inputs and notices."""
from pathlib import Path
import hashlib
import json
import os
import shutil
import zipfile

ROOT = Path(__file__).resolve().parents[1]


def digest(path):
    return hashlib.file_digest(path.open("rb"), "sha256").hexdigest()


def main():
    build = ROOT / "tools/video-build"
    runtime = ROOT / "tools/video"
    result = build / "result"
    binary = result / "libmpv-2.dll"
    expected = (result / "binary-sha256.txt").read_text().split()[0]
    assert digest(binary) == expected
    config = (result / "ffmpeg-config.h").read_text()
    assert "#define CONFIG_GPL 0" in config and "#define CONFIG_NONFREE 0" in config and "#define CONFIG_VERSION3 0" in config
    options = {item["name"]: item["value"] for item in json.loads((result / "mpv-buildoptions.json").read_text())}
    assert options["gpl"] is False and options["libmpv"] is True
    imports = (result / "pe-imports.txt").read_text()
    assert "libgcc_s" not in imports and "libstdc++" not in imports and "libwinpthread" not in imports
    links = json.loads((result / "mpv-link.json").read_text())
    link = next(item["command"] for item in links if item["output"] == "libmpv-2.dll").replace("\\", "/")
    assert "/prefix/lib/libiconv.a" in link and "/ucrt64/lib/libiconv.a" not in link
    runtime.mkdir(exist_ok=True)
    shutil.copy2(binary, runtime / "libmpv-2.dll")
    materials = [build / "sources.lock.json", ROOT / "tools/media-build/sources.lock.json", build / "build.sh", build / "README.md",
                 ROOT / "scripts/build-video.py", ROOT / "scripts/fetch-video-sources.py", ROOT / "scripts/stage-video.py",
                 ROOT / "scripts/verify-video.py", ROOT / "scripts/bootstrap-media-toolchain.py"]
    sources = json.loads((build / "sources.lock.json").read_text())
    materials.extend(build / "downloads" / s["archive"] for s in sources)
    media = json.loads((ROOT / "tools/media-build/sources.lock.json").read_text())
    materials.extend(ROOT / "tools/media-build/downloads" / s["archive"] for s in media if s["name"] in ("FFmpeg", "dav1d"))
    materials.extend(path for path in result.iterdir() if path.is_file() and path.name != binary.name)
    source_path = runtime / "Video-corresponding-source.zip"
    manifest = {"schema": 1, "license": "LGPL-2.1-or-later", "binary_sha256": expected,
                "files": {p.relative_to(ROOT).as_posix(): digest(p) for p in materials}}
    with zipfile.ZipFile(source_path, "w", zipfile.ZIP_DEFLATED, compresslevel=6) as archive:
        for path in materials:
            archive.write(path, path.relative_to(ROOT).as_posix())
        archive.writestr("source-manifest.json", json.dumps(manifest, indent=2))
    # Original archives above retain every component's complete license documents.
    work = Path(os.environ["LOCALAPPDATA"]) / "SonoraMediaBuild-v1/video-work/src/mpv"
    shutil.copy2(work / "LICENSE.LGPL", runtime / "Video-COPYING-LGPLv2.1.txt")
    shutil.copy2(ROOT / "tools/media/LICENSE-toolchain-runtime.txt", runtime / "Video-LICENSE-toolchain-runtime.txt")
    (runtime / "VIDEO-SOURCE-AVAILABILITY.md").write_text(
        "# Sonora video runtime\n\nThe separate libmpv-2.dll is built with mpv GPL code disabled and FFmpeg GPL, nonfree and version3 code disabled. "
        "It can be replaced by an ABI-compatible libmpv-2.dll; Sonora does not prevent replacement or debugging of modifications to this library.\n\n"
        "Video-corresponding-source.zip includes complete pinned source archives for mpv, FFmpeg, dav1d, libplacebo, libass, FreeType, HarfBuzz, FriBidi and libiconv, "
        "including their original copyright/license texts, the build script, source hashes, toolchain version record, configuration and import record. "
        "FreeType is used under its FreeType License; libass and HarfBuzz retain their permissive licenses. "
        "See each original archive for full terms. The GCC runtime exception is retained alongside the DLL.\n\n"
        "Extract the source ZIP at the root of a source checkout. Use the private UCRT64 environment described by scripts/bootstrap-media-toolchain.py, "
        "then run python scripts/build-video.py. No source patches are applied. Windows MAX_PATH test-fixture exclusions affect unpacking of disabled regression "
        "test assets only; all original source archives remain complete. Build output: tools/video-build/result/libmpv-2.dll. "
        "The standalone GPL FFmpeg compatibility tool has its own different source bundle and is not linked into this LGPL runtime.\n", "utf-8")
    files = ["libmpv-2.dll", source_path.name, "Video-COPYING-LGPLv2.1.txt", "Video-LICENSE-toolchain-runtime.txt", "VIDEO-SOURCE-AVAILABILITY.md"]
    (runtime / "video-manifest.json").write_text(json.dumps({"schema": 1, "component": "libmpv", "build": "Sonora-controlled-LGPL", "dll": "libmpv-2.dll", "dll_sha256": expected,
        "mpv_commit": sources[0]["commit"], "license": "LGPL-2.1-or-later", "files": {name: digest(runtime / name) for name in files}}, indent=2) + "\n", "utf-8")
    print(json.dumps({"staged": True, "dll_sha256": expected, "dll_bytes": binary.stat().st_size}))


if __name__ == "__main__":
    main()
