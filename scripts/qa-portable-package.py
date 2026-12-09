"""Verify shipped ZIPs contain the built runtime and no personal profile."""
from pathlib import Path
import argparse
import hashlib
import json
import zipfile
import io

ROOT = Path(__file__).resolve().parents[1]
# 这两个「对应源码」zip 改由发行附件单独提供，不再进便携包。
EXTERNAL_SOURCES = ("FFmpeg-corresponding-source.zip", "Video-corresponding-source.zip")

def verify(folder):
    results = []
    version = json.loads((ROOT / "package.json").read_text("utf-8"))["version"]
    update = folder.parent / (folder.name.removesuffix("-portable") + ".sonora-update.zip")
    for path in (Path(str(folder) + ".zip"), update):
        expected = Path(str(path) + ".sha256").read_text().split()[0]
        assert hashlib.file_digest(path.open("rb"), "sha256").hexdigest() == expected
        with zipfile.ZipFile(path) as archive:
            assert archive.testzip() is None
            if path == update:
                manifest = json.loads(archive.read("sonora-update.json"))
                assert manifest["version"] == version and manifest["min_version"] == "0.5.0"
                for row in manifest["files"]:
                    assert row["path"].split("/")[0] != "data"
                    data = archive.read("payload/" + row["path"])
                    assert len(data) == row["size"] and hashlib.sha256(data).hexdigest() == row["sha256"]
                assert archive.read("payload/Sonora.exe") == (folder / "Sonora.exe").read_bytes()
                prefix = "payload/"
            else:
                assert not any("/data/" in n and not n.endswith("/data/") for n in archive.namelist())
                for name in ("media/ffmpeg.exe", "media/media-manifest.json", "media/libmpv-2.dll", "media/video-manifest.json", "media/SOURCES-EXTERNAL.md", "licenses/DEPENDENCIES.json", "THIRD-PARTY-NOTICES.md", "docs/便携集成与格式扩展实施记录.md"):
                    assert folder.name + "/" + name in archive.namelist(), name
                for name in EXTERNAL_SOURCES:
                    assert folder.name + "/media/" + name not in archive.namelist(), name + " 应改由发行附件单独提供"
                prefix = folder.name + "/"
            media = json.loads(archive.read(prefix + "media/media-manifest.json"))
            video = json.loads(archive.read(prefix + "media/video-manifest.json"))
            assert video["build"] == "Sonora-controlled-LGPL"
            for name, sha in video["files"].items():
                if name in EXTERNAL_SOURCES: continue
                assert hashlib.sha256(archive.read(prefix + "media/" + name)).hexdigest() == sha
            with zipfile.ZipFile(ROOT / "tools/video/Video-corresponding-source.zip") as source:
                assert source.testzip() is None
                materials = json.loads(source.read("source-manifest.json"))
                assert materials["binary_sha256"] == video["files"]["libmpv-2.dll"]
                for name, sha in materials["files"].items():
                    assert hashlib.sha256(source.read(name)).hexdigest() == sha
            for name, sha in media["files"].items():
                if name in EXTERNAL_SOURCES: continue
                assert hashlib.sha256(archive.read(prefix + "media/" + name)).hexdigest() == sha
            with zipfile.ZipFile(ROOT / "tools/media/FFmpeg-corresponding-source.zip") as source:
                assert source.testzip() is None
                materials = json.loads(source.read("source-manifest.json"))
                assert materials["binary_sha256"] == media["files"]["ffmpeg.exe"]
                for name, sha in materials["files"].items():
                    assert hashlib.sha256(source.read(name)).hexdigest() == sha
        results.append({"name": path.name, "sha256": expected, "bytes": path.stat().st_size, "verified": True})
    output = ROOT / "artifacts/portable-integration-20261018/package-verification.json"
    output.write_text(json.dumps(results, ensure_ascii=False, indent=2), "utf-8")
    print(json.dumps(results, ensure_ascii=False))

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__); parser.add_argument("folder", type=Path)
    verify(parser.parse_args().folder.resolve(strict=True))
