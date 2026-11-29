"""Decode fixed samples, test the actual CLI contract, and inventory declared codecs."""
from pathlib import Path
import argparse
import array
import hashlib
import json
import math
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]

def run(binary, args):
    result = subprocess.run([str(binary), "-hide_banner", "-v", "error"] + args, capture_output=True, timeout=90)
    if result.returncode: raise RuntimeError(result.stderr.decode("utf-8", errors="replace"))
    return result.stdout

def verify(binary, fixtures):
    required = "aac ac3 eac3 alac ape atrac3 atrac3plus amrnb amrwb cook dca flac mp1float mp2float mp3float mpc7 mpc8 opus real_144 real_288 shorten speex tak tta vorbis wavpack wmav1 wmav2 wmapro wmalossless pcm_f32le dsd_lsbf dsd_msbf h264 hevc libdav1d vp8 vp9 mpeg1video mpeg2video mpeg4 msmpeg4 wmv1 wmv2 wmv3 vc1 rv10 rv20 rv30 rv40".split()
    text = run(binary, ["-decoders"]).decode("utf-8", errors="replace")
    decoders = {line.split()[1] for line in text.splitlines() if len(line.split()) > 2 and len(line.split()[0]) == 6}
    missing = set(required) - decoders
    if missing: raise RuntimeError("Declared decoders missing: " + repr(sorted(missing)))
    # Some versions send informational build output to stderr.
    config = subprocess.run([str(binary), "-buildconf"], capture_output=True, timeout=20)
    config = (config.stdout + config.stderr).decode("utf-8", errors="replace")
    for flag in ("--enable-libx264", "--enable-libdav1d", "--disable-autodetect", "--disable-network", "--enable-gpl", "--enable-version3"):
        if flag not in config: raise RuntimeError("Missing controlled configuration: " + flag)
    if "--enable-nonfree" in config: raise RuntimeError("Nonfree configuration is not permitted")
    protocols = run(binary, ["-protocols"]).decode()
    if any(n in protocols.split() for n in ("http", "https", "tcp", "udp", "ftp", "tls")): raise RuntimeError("Network unexpectedly enabled")
    rows = []
    provenance = json.loads((fixtures / "provenance.json").read_text("utf-8"))
    for row in provenance["fixtures"]:
        path = fixtures / row["file"]
        if hashlib.sha256(path.read_bytes()).hexdigest() != row["sha256"]: raise RuntimeError("Reference fixture changed")
        data = run(binary, ["-i", str(path), "-f", "null", "-"])
        rows.append({"fixture": row["file"], "decoded": True})
    with tempfile.TemporaryDirectory(prefix="sonora-media-qa-") as tmp:
        folder = Path(tmp)
        for ext, codec in [("wma", "wmav2"), ("wv", "wavpack"), ("tta", "tta"), ("ac3", "ac3"), ("eac3", "eac3"), ("flac", "flac"), ("m4b", "aac"), ("aiff", "pcm_s16be"), ("au", "pcm_mulaw")]:
            path = folder / ("声道 测试." + ext)
            run(binary, ["-f", "lavfi", "-i", "aevalsrc=0.1*sin(2*PI*440*t)|0.06*sin(2*PI*660*t):s=44100:d=1.2", "-c:a", codec, str(path)])
            for seek in ("0", "0.6"):
                pcm = run(binary, ["-ss", seek, "-protocol_whitelist", "file,pipe", "-i", str(path), "-map", "0:a:0", "-ac", "2", "-ar", "44100", "-c:a", "pcm_f32le", "-f", "f32le", "pipe:1"])
                samples = array.array("f", pcm)
                if len(samples) < 20000 or not all(math.isfinite(v) for v in samples) or max(abs(v) for v in samples) < .01:
                    raise RuntimeError("PCM decode/seek failed: " + ext)
                left = sum(v*v for v in samples[0::2]) / (len(samples)//2)
                right = sum(v*v for v in samples[1::2]) / (len(samples)//2)
                if not left > right * 1.5: raise RuntimeError("Stereo channel regression: " + ext)
            rows.append({"audio": ext, "decode_seek_stereo": True})
        for name in ("hevc10.mkv", "av1.mkv", "vp9.webm"):
            output = folder / (name + ".mp4")
            run(binary, ["-i", str(fixtures / name), "-vf", "scale=w='min(1920,iw)':h=-2", "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-movflags", "+faststart", str(output)])
            run(binary, ["-i", str(output), "-f", "null", "-"])
            rows.append({"video": name, "h264_conversion": True})
        output = folder / "H264 AAC 音视频.mp4"
        run(binary, ["-f", "lavfi", "-i", "testsrc2=s=96x64:r=12:d=0.8", "-f", "lavfi", "-i", "sine=frequency=440:duration=0.8", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-ac", "2", "-movflags", "+faststart", str(output)])
        run(binary, ["-i", str(output), "-f", "null", "-"])
        rows.append({"h264_aac_mux_decode": True})
    return {"binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(), "required_decoders_present": required, "checks": rows, "network_disabled": True}

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "tools/media-build/result/ffmpeg.exe")
    parser.add_argument("--fixtures", type=Path, default=ROOT / "src-tauri/tests/fixtures/media")
    parser.add_argument("--output", type=Path, default=ROOT / "tools/media-build/qa-result.json")
    args = parser.parse_args()
    result = verify(args.binary.resolve(strict=True), args.fixtures)
    args.output.write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", "utf-8")
    print(json.dumps({"verified": True, "checks": len(result["checks"]), "decoders": len(result["required_decoders_present"]), "binary_sha256": result["binary_sha256"]}, indent=2))
