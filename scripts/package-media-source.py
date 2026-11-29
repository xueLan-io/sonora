"""Install the validated controlled FFmpeg and its complete source/build materials."""
from pathlib import Path
import hashlib
import importlib.util
import json
import re
import shutil
import tarfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
BUILD = ROOT / "tools/media-build"
MEDIA = ROOT / "tools/media"

def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts" / filename)
    module = importlib.util.module_from_spec(spec); spec.loader.exec_module(module)
    return module

def sha(path):
    with path.open("rb") as f: return hashlib.file_digest(f, "sha256").hexdigest()

if __name__ == "__main__":
    bootstrap = load("bootstrap", "bootstrap-media-toolchain.py")
    checker = load("checker", "verify-media.py")
    result = BUILD / "result"
    binary_hash = sha(result / "ffmpeg.exe")
    qa = json.loads((BUILD / "qa-result.json").read_text("utf-8"))
    if qa["binary_sha256"] != binary_hash: raise RuntimeError("Candidate media QA is missing or stale")
    imports = re.findall(r"DLL Name: (\S+)", (result / "pe-imports.txt").read_text("utf-8"))
    allowed = {"kernel32.dll", "advapi32.dll", "bcrypt.dll", "ole32.dll", "user32.dll", "shell32.dll", "ws2_32.dll", "secur32.dll", "avicap32.dll", "gdi32.dll", "msvcrt.dll", "ntdll.dll", "shlwapi.dll", "vfw32.dll", "winmm.dll", "crypt32.dll"}
    allowed.update({"ucrtbase.dll", "oleaut32.dll", "d3d11.dll", "dxgi.dll"})
    if not imports or any(n.lower() not in allowed and not n.lower().startswith("api-ms-win-") for n in imports):
        raise RuntimeError("Unexpected non-system DLL import: " + repr(imports))
    records = BUILD / "records"
    records.mkdir(exist_ok=True)
    for path in result.iterdir():
        if path.is_file() and path.suffix != ".exe": shutil.copy2(path, records / path.name)
    shutil.copy2(BUILD / "build.log", records / "build.log")
    shutil.copy2(BUILD / "toolchain-packages.txt", records / "toolchain-packages.txt")
    shutil.copy2(BUILD / "qa-result.json", records / "qa-result.json")
    if (BUILD / "source-guard-qa.json").exists():
        shutil.copy2(BUILD / "source-guard-qa.json", records / "source-guard-qa.json")
    work = bootstrap.CACHE / "work"
    for name, source in {
        "x264-config.log": work / "src/x264-b35605ace3ddf7c1a5d67a2eb553f034aef41d55/config.log",
        "x264-config.mak": work / "src/x264-b35605ace3ddf7c1a5d67a2eb553f034aef41d55/config.mak",
        "dav1d-meson-log.txt": work / "dav1d-build/meson-logs/meson-log.txt",
        "ffmpeg-config.mak": work / "src/ffmpeg-8.1.3/ffbuild/config.mak",
    }.items(): shutil.copy2(source, records / name)
    licenses = BUILD / "licenses"
    licenses.mkdir(exist_ok=True)
    lock = json.loads((BUILD / "sources.lock.json").read_text("utf-8"))
    inputs = []
    for row in lock:
        if row["name"] == "MSYS2 build environment": continue
        source = BUILD / "downloads" / row["archive"]
        if sha(source) != row["sha256"]: raise RuntimeError("Source archive changed")
        inputs.append(source)
        with tarfile.open(source) as archive:
            for member in archive.getmembers():
                parts = Path(member.name).parts
                if len(parts) == 2 and member.isfile() and (parts[-1].startswith("COPYING") or parts[-1].startswith("LICENSE")):
                    (licenses / (row["name"] + "-" + parts[-1] + ".txt")).write_bytes(archive.extractfile(member).read())
    for name in ("gcc", "libgcc", "crt", "headers", "winpthreads", "libwinpthread"):
        source = bootstrap.MSYS / "ucrt64/share/licenses" / name
        shutil.copytree(source, licenses / ("toolchain-" + name), dirs_exist_ok=True)
    scripts = ["fetch-media-sources.py", "bootstrap-media-toolchain.py", "build-media.py", "package-media-source.py", "verify-media.py", "qa-controlled-media.py", "qa-media-source-guards.py"]
    paths = inputs + [ROOT / "scripts" / n for n in scripts]
    paths += [BUILD / n for n in ("README.md", "PATCHES.md", "LICENSE-build-scripts.txt", "build.sh", "sources.lock.json")]
    paths.append(MEDIA / "SOURCE-AVAILABILITY.md")
    paths += [p for p in sorted((ROOT / "src-tauri/tests/fixtures/media").iterdir()) if p.is_file()]
    paths += [p for folder in (records, licenses) for p in sorted(folder.rglob("*")) if p.is_file()]
    files = {p.relative_to(ROOT).as_posix(): sha(p) for p in paths}
    source_zip = MEDIA / "FFmpeg-corresponding-source.zip"
    with zipfile.ZipFile(source_zip, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for path in paths: z.write(path, path.relative_to(ROOT).as_posix())
        z.writestr("source-manifest.json", json.dumps({"schema": 1, "binary_sha256": binary_hash, "files": files}, indent=2) + "\n")
    checker.verify_source(source_zip)
    shutil.copy2(result / "ffmpeg.exe", MEDIA / "ffmpeg.exe")
    shutil.copy2(licenses / "FFmpeg-COPYING.GPLv3.txt", MEDIA / "COPYING-GPLv3.txt")
    shutil.copy2(licenses / "x264-COPYING.txt", MEDIA / "LICENSE-x264.txt")
    shutil.copy2(licenses / "dav1d-COPYING.txt", MEDIA / "LICENSE-dav1d.txt")
    runtime_licenses = "\n\n".join(p.relative_to(licenses).as_posix() + "\n\n" + p.read_text("utf-8", errors="replace") for p in sorted(licenses.rglob("*")) if p.is_file() and p.relative_to(licenses).parts[0].startswith("toolchain-"))
    (MEDIA / "LICENSE-toolchain-runtime.txt").write_text(runtime_licenses, "utf-8")
    (MEDIA / "BINARY-SHA256.txt").write_text(binary_hash + "  ffmpeg.exe\n", "utf-8")
    (MEDIA / "BUILD-INFO.txt").write_text((result / "version.txt").read_text("utf-8") + "\nControlled Sonora build, source archives unmodified; external media libraries: x264 and dav1d.\nSystem DLL imports: " + ", ".join(imports) + "\n\n" + (result / "toolchain.txt").read_text("utf-8"), "utf-8")
    names = ["ffmpeg.exe", "BUILD-INFO.txt", "COPYING-GPLv3.txt", "LICENSE-x264.txt", "LICENSE-dav1d.txt", "LICENSE-toolchain-runtime.txt", "SOURCE-AVAILABILITY.md", "BINARY-SHA256.txt", source_zip.name]
    (MEDIA / "media-manifest.json").write_text(json.dumps({"schema": 1, "component": "FFmpeg 8.1.3 + x264 + dav1d 1.5.4", "files": {n: sha(MEDIA / n) for n in names}}, indent=2) + "\n", "utf-8")
    checker.verify(MEDIA)
    print(json.dumps({"binary_sha256": binary_hash, "binary_bytes": (MEDIA / "ffmpeg.exe").stat().st_size, "source_zip_bytes": source_zip.stat().st_size, "source_files": len(files), "dll_imports": imports}, indent=2))
