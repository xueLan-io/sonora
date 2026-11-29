"""Check that packaging rejects missing, stale, or corrupt corresponding sources."""
from pathlib import Path
import hashlib
import importlib.util
import json
import shutil
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("verify_media", ROOT / "scripts/verify-media.py")
checker = importlib.util.module_from_spec(spec); spec.loader.exec_module(checker)

def rewrite_source(path, removed):
    with zipfile.ZipFile(path) as z: files = {n: z.read(n) for n in z.namelist()}
    manifest = json.loads(files["source-manifest.json"])
    del files[removed]; del manifest["files"][removed]
    files["source-manifest.json"] = json.dumps(manifest).encode()
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        for name, data in files.items(): z.writestr(name, data)

if __name__ == "__main__":
    rows = []
    checker.verify(ROOT / "tools/media")
    manifest = json.loads((ROOT / "tools/media/media-manifest.json").read_text("utf-8"))
    with tempfile.TemporaryDirectory(prefix="sonora-source-guard-") as tmp:
        for case in ("missing-source-zip", "corrupt-binary", "different-binary", "missing-dav1d-source", "missing-build-script"):
            folder = Path(tmp) / case; folder.mkdir()
            for name in [*manifest["files"], "media-manifest.json"]: shutil.copy2(ROOT / "tools/media" / name, folder / name)
            edited = json.loads(json.dumps(manifest))
            source = folder / "FFmpeg-corresponding-source.zip"
            if case == "missing-source-zip": source.unlink()
            elif case in ("corrupt-binary", "different-binary"):
                (folder / "ffmpeg.exe").write_bytes(b"A binary from another release")
                if case == "different-binary": edited["files"]["ffmpeg.exe"] = hashlib.sha256((folder / "ffmpeg.exe").read_bytes()).hexdigest()
            else:
                removed = "tools/media-build/downloads/dav1d-1.5.4.tar.xz" if case == "missing-dav1d-source" else "tools/media-build/build.sh"
                rewrite_source(source, removed)
                edited["files"][source.name] = hashlib.sha256(source.read_bytes()).hexdigest()
            (folder / "media-manifest.json").write_text(json.dumps(edited), "utf-8")
            try: checker.verify(folder)
            except (RuntimeError, FileNotFoundError, KeyError) as error: rows.append({"case": case, "rejected": True, "reason": str(error)})
            else: raise AssertionError("Invalid media/source material was accepted: " + case)
    output = ROOT / "tools/media-build/source-guard-qa.json"
    output.write_text(json.dumps(rows, indent=2) + "\n", "utf-8")
    print(json.dumps({"passed": len(rows), "cases": rows}, indent=2))
