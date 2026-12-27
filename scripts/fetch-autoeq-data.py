"""下载并解析 AutoEq 的 FixedBandEQ 曲线（MIT）。

用法：`python scripts/fetch-autoeq-data.py [输出路径]`
默认输出到系统临时目录的 `autoeq-fixedband-raw.jsonl`，每行：
`[型号, 测量来源, 形态, preamp, [十段增益 dB]]`。

仅构建内置数据时使用，不参与应用运行时，也不需要联网。
"""
import concurrent.futures
import json
import os
import re
import sys
import tempfile
import time
import urllib.parse
import urllib.request
from pathlib import Path

API = "https://api.github.com/repos/jaakkopasanen/AutoEq"
RAW = "https://raw.githubusercontent.com/jaakkopasanen/AutoEq/master/"
SOURCES = [
    "Auriculares Argentina", "Bakkwatan", "DHRME", "Fahryst", "Filk", "Harpo",
    "Headphone.com Legacy", "Hi End Portable", "HypetheSonics", "Innerfidelity",
    "Jaytiss", "Kazi", "Kuulokenurkka", "Regan Cipher", "RikudouGoku", "Rtings",
    "Super Review", "Ted's Squig Hoard", "ToneDeafMonk", "crinacle",
    "freeryder05", "kr0mka", "oratory1990",
]
UA = {"User-Agent": "sonora-autoeq-data"}
PRE = re.compile("Preamp:[ ]*(-?[0-9.]+)[ ]*dB")
ROW = re.compile(
    "Filter[ ]+([0-9]+):[ ]*ON[ ]+PK[ ]+Fc[ ]+([0-9]+)[ ]*Hz[ ]+Gain[ ]+(-?[0-9.]+)[ ]*dB[ ]+Q[ ]+([0-9.]+)"
)


def fetch_json(url):
    req = urllib.request.Request(url, headers=UA)
    with urllib.request.urlopen(req, timeout=60) as resp:
        return json.load(resp)


def list_paths():
    paths = []
    for source in SOURCES:
        url = f"{API}/git/trees/master:" + urllib.parse.quote(f"results/{source}") + "?recursive=1"
        tree = fetch_json(url).get("tree", [])
        for item in tree:
            p = f"results/{source}/{item['path']}"
            if p.endswith("FixedBandEQ.txt"):
                paths.append(p)
        time.sleep(0.2)
    return sorted(set(paths))


def parse(text):
    pre = PRE.search(text)
    rows = ROW.findall(text)
    if not pre or len(rows) != 10:
        return None
    rows.sort(key=lambda r: int(r[0]))
    return float(pre.group(1)), [float(r[2]) for r in rows]


def download(path):
    last = None
    for attempt in range(4):
        try:
            req = urllib.request.Request(RAW + urllib.parse.quote(path), headers=UA)
            text = urllib.request.urlopen(req, timeout=30).read().decode("utf-8")
            parsed = parse(text)
            if not parsed:
                raise ValueError("parse failed")
            return path, parsed, None
        except Exception as error:  # noqa: BLE001
            last = str(error)
            time.sleep(1.0 * (attempt + 1))
    return path, None, last


def main():
    out = Path(sys.argv[1]) if len(sys.argv) > 1 else (
        Path(tempfile.gettempdir()) / "autoeq-fixedband-raw.jsonl"
    )
    paths = list_paths()
    print(f"{len(paths)} FixedBandEQ files listed")
    errors = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=24) as pool:
        with open(out, "w", encoding="utf-8") as fh:
            for done, (path, parsed, error) in enumerate(pool.map(download, paths), 1):
                if parsed is None:
                    errors.append((path, error))
                else:
                    parts = path.split("/")
                    source = parts[1]
                    form = parts[2] if len(parts) >= 5 else ""
                    name = parts[-1].removesuffix(" FixedBandEQ.txt")
                    fh.write(json.dumps([name, source, form, parsed[0], parsed[1]], ensure_ascii=False) + "\n")
                if done % 1000 == 0:
                    print(done, "errors", len(errors), flush=True)
    print(f"done {len(paths)}, errors {len(errors)} -> {out}")
    for path, error in errors[:5]:
        print("  ", path, error)


if __name__ == "__main__":
    main()
