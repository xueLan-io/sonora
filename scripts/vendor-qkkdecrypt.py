"""Import a reviewed local QQKWK snapshot; never needed at application runtime."""
from pathlib import Path
import hashlib
import json
import shutil
import sys

source = Path(sys.argv[1]).resolve()
root = Path(__file__).resolve().parents[1]
destination = root / "tools/qkkdecrypt/vendor"
if destination.exists():
    raise SystemExit("Refusing to overwrite an existing vendor snapshot")
files = ["LICENSE", "README.md", "THIRD_PARTY_LICENSES.md", "native/kudog_native.c",
         "native/build_native.ps1", "assets/kudog_native.dll", "assets/kugou_key.xz"]
for path in (source / "src/Infrastructure").rglob("*"):
    rel = path.relative_to(source).as_posix()
    if path.is_file() and path.suffix in {".py", ".js", ".json"} and "out" not in path.parts:
        files.append(rel)
files += ["src/__init__.py", "src/Infrastructure/platforms/kuwo/runtime_m/out/recovered_signature.json"]
manifest = {}
for name in sorted(files):
    target = destination / name
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(source / name, target)
    manifest[name] = hashlib.sha256(target.read_bytes()).hexdigest()
(destination / "UPSTREAM-SHA256.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
print(f"Vendored {len(files)} upstream files, with SHA-256 provenance")
