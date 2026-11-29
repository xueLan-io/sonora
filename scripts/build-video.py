"""Build the pinned LGPL libmpv runtime in the private UCRT64 toolchain."""
from pathlib import Path
import hashlib
import importlib.util
import json
import os
import shutil
import subprocess
import tarfile

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("bootstrap", ROOT / "scripts/bootstrap-media-toolchain.py")
bootstrap = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bootstrap)


def main():
    work = bootstrap.CACHE / "video-work"
    (work / "src").mkdir(parents=True, exist_ok=True)
    sources = json.loads((ROOT / "tools/video-build/sources.lock.json").read_text("utf-8"))
    media = json.loads((ROOT / "tools/media-build/sources.lock.json").read_text("utf-8"))
    sources += [dict(s, name=s["name"].lower(), directory="tools/media-build/downloads") for s in media if s["name"] in ("FFmpeg", "dav1d")]
    assert {s["name"] for s in sources} == {"mpv", "libplacebo", "libass", "freetype", "harfbuzz", "fribidi", "libiconv", "ffmpeg", "dav1d"}
    for source in sources:
        path = ROOT / source.get("directory", "tools/video-build/downloads") / source["archive"]
        if hashlib.file_digest(path.open("rb"), "sha256").hexdigest() != source["sha256"]:
            raise RuntimeError("Video source checksum mismatch: " + str(path))
        destination = work / "src" / source["name"]
        if not destination.exists():
            with tarfile.open(path) as archive:
                roots = {m.name.split("/")[0] for m in archive.getmembers()}
                assert len(roots) == 1
                members = []
                for member in archive.getmembers():
                    if os.name == "nt" and len(str(work / "src" / member.name)) >= 250:
                        # HarfBuzz regression fixture names exceed MAX_PATH. Keep the
                        # complete original archive, but these disabled tests need not unpack.
                        if not {"test", "tests"}.intersection(Path(member.name).parts):
                            raise RuntimeError("Build input exceeds Windows MAX_PATH: " + member.name)
                        continue
                    members.append(member)
                archive.extractall(work / "src", members=members, filter="data")
                (work / "src" / roots.pop()).rename(destination)
    shutil.copy2(ROOT / "tools/video-build/build.sh", work / "build.sh")
    env = bootstrap.environment()
    env["SONORA_BUILD_JOBS"] = str(min(12, max(2, os.cpu_count() or 2)))
    log = ROOT / "tools/video-build/build.log"
    with log.open("w", encoding="utf-8") as output:
        subprocess.run([str(bootstrap.MSYS / "usr/bin/bash.exe"), "-lc", "cd \"$(cygpath -u '" + str(work).replace("\\", "/") + "')\" && bash build.sh"], cwd=work, env=env, stdout=output, stderr=subprocess.STDOUT, check=True)
    shutil.copytree(work / "result", ROOT / "tools/video-build/result", dirs_exist_ok=True)
    print("Controlled video build complete")


if __name__ == "__main__":
    main()
