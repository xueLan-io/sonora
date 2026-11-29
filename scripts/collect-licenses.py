"""Collect exact Cargo license texts and inventory without inventing a project license."""
from pathlib import Path
import json
import shutil
import subprocess

ROOT = Path(__file__).resolve().parents[1]

def collect(destination: Path):
    destination.mkdir(parents=True, exist_ok=True)
    metadata = json.loads(subprocess.check_output([
        "cargo", "+1.97.1", "metadata", "--offline", "--format-version", "1", "--manifest-path", str(ROOT / "src-tauri/Cargo.toml")
    ], cwd=ROOT).decode("utf-8"))
    inventory = []
    for package in sorted(metadata["packages"], key=lambda p: (p["name"], p["version"])):
        if package["name"] == "sonora": continue
        source = Path(package["manifest_path"]).parent
        folder = destination / "rust" / f'{package["name"]}-{package["version"]}'
        found = []
        candidates = list(source.iterdir())
        if package.get("license_file"):
            declared = Path(package["license_file"])
            candidates.append(declared if declared.is_absolute() else source / declared)
        for file in dict.fromkeys(candidates):
            if file.is_file() and file.name.lower().startswith(("license", "licence", "copying", "notice", "unlicense", "copyright")):
                folder.mkdir(parents=True, exist_ok=True)
                shutil.copy2(file, folder / file.name)
                found.append(str((folder / file.name).relative_to(destination)).replace("\\", "/"))
        declarations = []
        if not found:
            # Keep upstream declarations as evidence; do not manufacture license texts.
            folder.mkdir(parents=True, exist_ok=True)
            for file in source.iterdir():
                if file.is_file() and (file.name == "Cargo.toml" or file.name.lower().startswith("readme")):
                    shutil.copy2(file, folder / file.name)
                    declarations.append(str((folder / file.name).relative_to(destination)).replace("\\", "/"))
        inventory.append({"name": package["name"], "version": package["version"], "license": package["license"], "repository": package["repository"], "texts": found, "declarations": declarations})
    shutil.copy2(ROOT / "app/icons/LICENSE-Lucide.txt", destination / "LICENSE-Lucide.txt")
    (destination / "DEPENDENCIES.json").write_text(json.dumps(inventory, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return inventory

if __name__ == "__main__":
    import sys
    result = collect(Path(sys.argv[1]) if len(sys.argv)>1 else ROOT / "artifacts/licenses")
    print(json.dumps({"components": len(result), "missing_root_license_texts": [p["name"] for p in result if not p["texts"]]}))
