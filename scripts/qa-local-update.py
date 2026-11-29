"""Exercise real .NET ZIP extraction against corrupt and traversal fixtures."""
from pathlib import Path
import hashlib
import json
import subprocess
import zipfile

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "artifacts/portable-integration-20261018/archive-tests"
OUT.mkdir(parents=True, exist_ok=True)
PROBE = ROOT / "src-tauri/target/debug/examples/update_probe.exe"

data = {"Sonora.exe": b"new program", "portable.flag": b"portable", "media/readme.txt": b"compat"}
manifest = {"schema":1,"product":"Sonora","platform":"windows-x86_64","version":"0.5.1","min_version":"0.5.0","notes":"QA only",
            "files":[{"path":p,"size":len(b),"sha256":hashlib.sha256(b).hexdigest()} for p,b in data.items()]}
results = []
for case in ("valid", "traversal", "backslash", "duplicate", "symlink", "personal-data", "wrong-product", "damaged", "portable-zip"):
    path=OUT/f"{case}.zip"
    meta=json.loads(json.dumps(manifest))
    if case=="wrong-product": meta["product"]="Other"
    if case=="personal-data": meta["files"][0]["path"]="data/library.redb"
    with zipfile.ZipFile(path,"w",zipfile.ZIP_DEFLATED) as z:
        if case=="portable-zip": z.writestr("Sonora-portable/Sonora.exe",b"not an update")
        else:
            z.writestr("sonora-update.json",json.dumps(meta))
            for name,b in data.items(): z.writestr("payload/"+name,b"bad program" if case=="damaged" and name=="Sonora.exe" else b)
            if case=="traversal": z.writestr("payload/../../escaped.txt",b"escape")
            if case=="backslash": z.writestr("payload/..\\escaped.txt",b"escape")
            if case=="duplicate": z.writestr("payload/SONORA.EXE",b"duplicate")
            if case=="symlink":
                info=zipfile.ZipInfo("payload/media/link");info.create_system=3;info.external_attr=(0o120777<<16);z.writestr(info,"../../outside")
    report=OUT/f"{case}.json"
    run=subprocess.run([str(PROBE),str(path),str(report)],cwd=ROOT)
    value=json.loads(report.read_text("utf-8")); expected=case=="valid"
    assert value["ok"] is expected,(case,value)
    assert run.returncode==(0 if expected else 1),(case,run.returncode)
    results.append({"case":case,**value})
(OUT/"summary.json").write_text(json.dumps(results,ensure_ascii=False,indent=2),encoding="utf-8")
print(json.dumps({"passed":len(results),"report":str(OUT/"summary.json")},ensure_ascii=False))
