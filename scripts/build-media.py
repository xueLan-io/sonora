"""Build pinned media sources using the private UCRT64 toolchain.

python scripts/fetch-media-sources.py
python scripts/bootstrap-media-toolchain.py
python scripts/build-media.py
No system PATH changes. See tools/media-build/README.md.
"""
from pathlib import Path
import hashlib
import importlib.util
import json
import os
import shutil
import subprocess

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("bootstrap", ROOT / "scripts/bootstrap-media-toolchain.py")
bootstrap = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bootstrap)

if __name__ == "__main__":
    work = bootstrap.CACHE / "work"
    (work / "inputs").mkdir(parents=True, exist_ok=True)
    lock = json.loads((ROOT / "tools/media-build/sources.lock.json").read_text("utf-8"))
    for source in lock:
        if source["name"] == "MSYS2 build environment": continue
        path = ROOT / "tools/media-build/downloads" / source["archive"]
        with path.open("rb") as f: digest = hashlib.file_digest(f, "sha256").hexdigest()
        if digest != source["sha256"]: raise RuntimeError("Source checksum mismatch: " + str(path))
        shutil.copy2(path, work / "inputs" / path.name)
    shutil.copy2(ROOT / "tools/media-build/build.sh", work / "build.sh")
    env = bootstrap.environment()
    env["SONORA_BUILD_JOBS"] = str(min(12, max(2, os.cpu_count() or 2)))
    log = ROOT / "tools/media-build/build.log"
    with log.open("w", encoding="utf-8") as output:
        subprocess.run([str(bootstrap.MSYS / "usr/bin/bash.exe"), "-lc", "cd \"$(cygpath -u '" + str(work).replace("\\", "/") + "')\" && bash build.sh"],
                       cwd=work, env=env, stdout=output, stderr=subprocess.STDOUT, check=True)
    shutil.copytree(work / "result", ROOT / "tools/media-build/result", dirs_exist_ok=True)
    print("Build completed: tools/media-build/result/ffmpeg.exe")
