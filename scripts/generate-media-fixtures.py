"""Generate tiny synthetic reference media before replacing the old encoder build.

These files contain only FFmpeg's generated test patterns and sine waves.
They are retained as test data; the old executable is not a runtime dependency.
"""
from pathlib import Path
import hashlib
import json
import subprocess

ROOT = Path(__file__).resolve().parents[1]
DEST = ROOT / "src-tauri/tests/fixtures/media"

if __name__ == "__main__":
    DEST.mkdir(parents=True, exist_ok=True)
    rows = []
    for name, codec, extra in [
        ("hevc10.mkv", "libx265", ["-pix_fmt", "yuv420p10le", "-x265-params", "log-level=error:pools=1:frame-threads=1"]),
        ("av1.mkv", "libaom-av1", ["-cpu-used", "8", "-threads", "2"]),
        ("vp9.webm", "libvpx-vp9", ["-cpu-used", "8", "-threads", "2"]),
        ("opus.ogg", "libopus", []),
    ]:
        audio = name.startswith("opus")
        args = ["-v", "error", "-f", "lavfi", "-i", "aevalsrc=0.1*sin(2*PI*440*t)|0.06*sin(2*PI*660*t):s=48000:d=1.2" if audio else "testsrc2=s=96x64:r=12:d=0.8", "-c:a" if audio else "-c:v", codec] + extra + [name]
        subprocess.run([str(ROOT / "tools/media/ffmpeg.exe")] + args, cwd=DEST, check=True)
        rows.append({"file": name, "sha256": hashlib.sha256((DEST / name).read_bytes()).hexdigest(), "args": args})
    (DEST / "provenance.json").write_text(json.dumps({"generator": "FFmpeg 7.1 gyan essentials, imageio-ffmpeg 0.6.0", "generator_sha256": "2ce797a0f88d7f067180338fb227f7b1928ea727bd9a4d7a1d022f7c52af71a3", "content": "Synthetic test patterns and sine waves; no third-party media", "fixtures": rows}, indent=2) + "\n", "utf-8")
