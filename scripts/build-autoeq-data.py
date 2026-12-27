"""构建声屿内置的 AutoEq 十段曲线数据（MIT）。

用法：先运行 `python scripts/fetch-autoeq-data.py` 下载/解析到
`autoeq-fixedband-raw.jsonl`，再运行本脚本生成
`src-tauri/assets/autoeq-fixedband.tsv.gz`。

数据来源：https://github.com/jaakkopasanen/AutoEq （MIT，Jaakko Pasanen）
取每个型号 `results/<来源>/<形态>/<型号>/<型号> FixedBandEQ.txt` 的十段增益。
底层测量来自 oratory1990、crinacle、Rtings 等第三方数据库，许可归各来源所有。
"""
import gzip
import hashlib
import io
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RAW = ROOT / "autoeq-fixedband-raw.jsonl"
OUT = ROOT / "src-tauri" / "assets" / "autoeq-fixedband.tsv.gz"
LIMIT = 12.0

# 同一型号有多个测量来源时，搜索默认把它们排得更靠前。
SOURCE_RANK = {
    "oratory1990": 0,
    "crinacle": 1,
    "Rtings": 2,
    "Innerfidelity": 3,
    "Super Review": 4,
    "Headphone.com Legacy": 5,
}


def slug(text: str, limit: int) -> str:
    s = re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")
    return s[:limit].strip("-")


def kind_of(form: str) -> str:
    form = form.lower()
    if "in-ear" in form or "earbud" in form:
        return "earbuds"
    return "headphones"


def main():
    if not RAW.exists():
        sys.exit(f"missing {RAW}; run scripts/fetch-autoeq-data.py first")
    entries = {}
    for line in RAW.read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        name, source, form, _preamp, gains = json.loads(line)
        name = " ".join(str(name).split())
        if not name or not isinstance(gains, list) or len(gains) != 10:
            continue
        if any(abs(g) > LIMIT + 1e-9 for g in gains):
            print("skip out-of-range", name, file=sys.stderr)
            continue
        kind = kind_of(form)
        digest = hashlib.sha1(f"{source}|{form}|{name}".encode("utf-8")).hexdigest()[:8]
        base = slug(name, 48) or "model"
        src = slug(source, 20) or "source"
        pid = f"builtin:d:ae-{src}-{base}-{digest}"
        gains = [round(float(g), 1) for g in gains]
        entries[pid] = (pid, name, source, kind, gains)

    ordered = sorted(
        entries.values(),
        key=lambda e: (SOURCE_RANK.get(e[2], 50), e[2], e[1].lower()),
    )
    buf = io.StringIO()
    buf.write("# id\tname\tsource\tkind\tg1..g10\n")
    for pid, name, source, kind, gains in ordered:
        cols = [pid, name, source, kind] + [f"{g:.1f}" for g in gains]
        buf.write("\t".join(cols) + "\n")
    OUT.parent.mkdir(parents=True, exist_ok=True)
    with open(OUT, "wb") as raw:
        with gzip.GzipFile(fileobj=raw, mode="wb", mtime=0, compresslevel=9) as gz:
            gz.write(buf.getvalue().encode("utf-8"))
    print(f"wrote {len(ordered)} entries -> {OUT} ({OUT.stat().st_size} bytes)")
    print(f"unique models: {len({e[1] for e in ordered})}")


if __name__ == "__main__":
    main()
