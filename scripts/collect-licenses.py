"""Collect exact Cargo license texts and inventory without inventing a project license.

许可证文本按内容哈希去重：约 1000 个文件里绝大多数是同几份 MIT / Apache-2.0 文本的副本，
逐包复制会让 licenses/rust 膨胀到 7 MB，去重后同一份文本只留一份，引用用手写清单记录。
保留全文（不做「只留链接」的裁剪），供源义务与合规阅读都不打折。
"""
from pathlib import Path
import hashlib
import json
import shutil
import subprocess

ROOT = Path(__file__).resolve().parents[1]
TEXTS = "texts"


def _store(texts: Path, source: Path, seen: dict) -> str:
    """把一份文本按内容去重后落盘，返回相对 texts/ 的文件名。"""
    data = source.read_bytes()
    key = hashlib.sha256(data).hexdigest()
    if key not in seen:
        name = f"{key[:16]}-{source.name}"
        (texts / name).write_bytes(data)
        seen[key] = name
    return seen[key]


def collect(destination: Path):
    destination.mkdir(parents=True, exist_ok=True)
    texts = destination / TEXTS
    # 增量更新：文本按内容哈希命名，相同内容覆盖同名文件即可，不必整目录删除。
    # 旧哈希文件若已不再被引用会保留（均为真实许可证文本，留着无害），
    # 避免每次打包都批量删除数百个文件触发环境的批量删除保护。
    texts.mkdir(exist_ok=True)
    seen: dict[str, str] = {}
    metadata = json.loads(subprocess.check_output([
        "cargo", "+1.97.1", "metadata", "--offline", "--format-version", "1", "--manifest-path", str(ROOT / "src-tauri/Cargo.toml")
    ], cwd=ROOT).decode("utf-8"))
    inventory = []
    for package in sorted(metadata["packages"], key=lambda p: (p["name"], p["version"])):
        if package["name"] == "sonora": continue
        source = Path(package["manifest_path"]).parent
        found = []
        candidates = list(source.iterdir())
        if package.get("license_file"):
            declared = Path(package["license_file"])
            candidates.append(declared if declared.is_absolute() else source / declared)
        for file in dict.fromkeys(candidates):
            if file.is_file() and file.name.lower().startswith(("license", "licence", "copying", "notice", "unlicense", "copyright")):
                found.append(f"{TEXTS}/{_store(texts, file, seen)}")
        declarations = []
        if not found:
            # Keep upstream declarations as evidence; do not manufacture license texts.
            for file in source.iterdir():
                if file.is_file() and (file.name == "Cargo.toml" or file.name.lower().startswith("readme")):
                    declarations.append(f"{TEXTS}/{_store(texts, file, seen)}")
        inventory.append({"name": package["name"], "version": package["version"], "license": package["license"], "repository": package["repository"], "texts": found, "declarations": declarations})
    shutil.copy2(ROOT / "app/icons/LICENSE-Lucide.txt", destination / "LICENSE-Lucide.txt")
    (destination / "DEPENDENCIES.json").write_text(json.dumps(inventory, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return inventory


if __name__ == "__main__":
    import sys
    result = collect(Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "artifacts/licenses")
    destination = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "artifacts/licenses"
    texts = destination / TEXTS
    print(json.dumps({
        "components": len(result),
        "unique_texts": len(list(texts.iterdir())) if texts.is_dir() else 0,
        "text_bytes": sum(p.stat().st_size for p in texts.iterdir()) if texts.is_dir() else 0,
        "missing_root_license_texts": [p["name"] for p in result if not p["texts"]],
    }))
