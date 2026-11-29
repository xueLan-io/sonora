"""Fetch pinned upstream inputs for the controlled Windows media build."""
from pathlib import Path
import concurrent.futures
import hashlib
import json
import time
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
DEST = ROOT / "tools/media-build/downloads"
INPUTS = [
    ("ffmpeg-8.1.3.tar.xz", "https://ffmpeg.org/releases/ffmpeg-8.1.3.tar.xz", "FFmpeg", "8.1.3", "https://ffmpeg.org/"),
    ("x264-b35605ace3ddf7c1a5d67a2eb553f034aef41d55.tar.gz", "https://code.videolan.org/videolan/x264/-/archive/b35605ace3ddf7c1a5d67a2eb553f034aef41d55/x264-b35605ace3ddf7c1a5d67a2eb553f034aef41d55.tar.gz", "x264", "b35605ace3ddf7c1a5d67a2eb553f034aef41d55", "https://code.videolan.org/videolan/x264"),
    ("dav1d-1.5.4.tar.xz", "https://download.videolan.org/pub/videolan/dav1d/1.5.4/dav1d-1.5.4.tar.xz", "dav1d", "1.5.4", "https://code.videolan.org/videolan/dav1d"),
    ("msys2-base-x86_64-20260927.tar.xz", "https://mirrors.tuna.tsinghua.edu.cn/msys2/distrib/x86_64/msys2-base-x86_64-20260927.tar.xz", "MSYS2 build environment", "20260927", "https://www.msys2.org/"),
]
HASHES = {
    "ffmpeg-8.1.3.tar.xz": "7138d28c96d9d3e3af4ee3d8cad72741f8ffb40da90c1112235dea3ecd3178a3",
    "x264-b35605ace3ddf7c1a5d67a2eb553f034aef41d55.tar.gz": "cd71a7515b0e9a012e1ac9b1f8415bebcaf6fc97d4db32286642ac4c0fbe24f9",
    "dav1d-1.5.4.tar.xz": "686616b7c69eb88d44459391ab25cac13b6647a3b288835c5784e71c1514a5c5",
    "msys2-base-x86_64-20260927.tar.xz": "ea2f31a0b6ade63914ce441ffb022f0f6aa96982bfefa2326460a26d5fb01322",
}

def fetch(row):
    filename, url, name, version, upstream = row
    path = DEST / filename
    if not path.exists():
        partial = path.with_suffix(path.suffix + ".download")
        for attempt in range(3):
            try:
                with urllib.request.urlopen(url, timeout=30) as response, partial.open("wb") as output:
                    size = int(response.headers.get("Content-Length", 0)); count = 0
                    while chunk := response.read(1024 * 1024):
                        output.write(chunk); count += len(chunk)
                        if count % (8 * 1024 * 1024) == 0: print(f"{name}: {count // 1024 // 1024} MiB", flush=True)
                    if size and count != size: raise RuntimeError("Truncated download")
                partial.replace(path); break
            except Exception as error:
                print(f"Retry {name}: {error}", flush=True)
                if attempt == 2: raise
                time.sleep(1)
    with path.open("rb") as data: digest = hashlib.file_digest(data, "sha256").hexdigest()
    if digest != HASHES[filename]: raise RuntimeError(f"Source checksum mismatch: {filename}")
    print(f"Downloaded {name} {version}: {path.stat().st_size} bytes, sha256={digest}", flush=True)
    return {"name": name, "version": version, "archive": filename, "url": url, "upstream": upstream, "sha256": digest, "bytes": path.stat().st_size}

if __name__ == "__main__":
    DEST.mkdir(parents=True, exist_ok=True)
    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool: results = list(pool.map(fetch, INPUTS))
    lock = ROOT / "tools/media-build/sources.lock.json"
    if lock.exists() and json.loads(lock.read_text("utf-8")) != results: raise RuntimeError("Pinned inputs changed")
    lock.write_text(json.dumps(results, ensure_ascii=False, indent=2) + "\n", "utf-8")
