"""Generate disposable encrypted audio and verify the source/bundled bridge."""
from pathlib import Path
import argparse
import base64
import hashlib
import json
import math
import struct
import subprocess
import sys
import wave

ROOT = Path(__file__).resolve().parents[1]
if not (ROOT / "tools/qkkdecrypt/bridge.py").is_file():
    print("解密后台源码不在本仓库（外置组件，随源单独分发）；跳过解密 QA。")
    raise SystemExit(0)
sys.path.insert(0, str(ROOT / "tools/qkkdecrypt"))
import bridge
from Crypto.Cipher import AES
from Crypto.Util.Padding import pad
from ncmdump.crypto import NCMRC4
from src.Infrastructure import kugou_decoder as kg


def fixtures(directory: Path, ffmpeg: Path) -> None:
    directory.mkdir(parents=True, exist_ok=False)
    source = directory / "source"
    source.mkdir()
    original = directory / "expected.wav"
    samples = b"".join(struct.pack("<hh", int(7000 * math.sin(i * 2 * math.pi * 440 / 44100)),
                                  int(4000 * math.sin(i * 2 * math.pi * 660 / 44100))) for i in range(44100 * 4))
    with wave.open(str(original), "wb") as wav:
        wav.setparams((2, 2, 44100, 0, "NONE", "not compressed"))
        wav.writeframes(samples)
    flac = directory / "expected.flac"
    subprocess.run([str(ffmpeg), "-v", "error", "-i", str(original), "-c:a", "flac", str(flac)], check=True)
    key = b"sonora-synthetic-fixture-key"
    key_enc = AES.new(bytes.fromhex("687A4852416D736F356B496E62617857"), AES.MODE_ECB).encrypt(pad(b"neteasecloudmusic" + key, 16))
    key_enc = bytes(b ^ 0x64 for b in key_enc)
    metadata = b"music:" + json.dumps({"format": "flac", "musicName": "Sonora NCM Fixture", "artist": [["QA", 1]], "album": "Synthetic", "albumPic": "http://127.0.0.1:1/never-fetch"}).encode()
    metadata = AES.new(bytes.fromhex("2331346c6a6b5f215c5d2630553c2728"), AES.MODE_ECB).encrypt(pad(metadata, 16))
    metadata = bytes(b ^ 0x63 for b in b"163 key(Don't modify):" + base64.b64encode(metadata))
    ncm = b"CTENFDAM\0\0" + struct.pack("<I", len(key_enc)) + key_enc + struct.pack("<I", len(metadata)) + metadata + bytes(13) + NCMRC4(key).decrypt(flac.read_bytes())
    (source / "fixture.ncm").write_bytes(ncm)
    (source / "fixture.lrc").write_text("[00:00.00]Synthetic fixture\n[00:01.00]Local lyrics survive import\n", encoding="utf-8")
    # Invert the Python reference tables to exercise the bundled native DLL decoder.
    own_key = bytes(range(16)) + b"\0"
    own_tables = kg._build_own_transform_tables(own_key)
    inverses = []
    for table in own_tables:
        inverse = [0] * 256
        for before, after in enumerate(table): inverse[after] = before
        inverses.append(inverse)
    pub = kg.load_public_key(ROOT / "tools/qkkdecrypt/vendor/assets/kugou_key.xz")
    tables = kg._build_pub_transform_tables()
    encrypted = bytes(inverses[i % len(inverses)][b ^ tables[i % len(tables)][pub[i // 16]]] for i, b in enumerate(original.read_bytes()))
    header = bytearray(1024)
    header[:16] = kg.KGM_MAGIC
    struct.pack_into("<III", header, 16, 1024, 3, 1)
    header[0x1c:0x2c] = own_key[:16]
    (source / "fixture.kgm").write_bytes(header + encrypted)
    (source / "broken.ncm").write_bytes(b"not encrypted audio")
    (source / "missing-client.mflac").write_bytes(b"not a real QQ music file")
    (directory / "source-hashes.json").write_text(json.dumps({p.name:bridge.digest(p) for p in source.iterdir()}, indent=2), encoding="utf-8")
    print(f"Fixtures: {directory}")


def check(directory: Path, backend: Path, ffmpeg: Path) -> None:
    output = directory / "bridge-output"
    output.mkdir(exist_ok=True)
    work = directory / "bridge-work"
    work.mkdir(exist_ok=True)
    def run(name: str, serial: str, out: Path = None) -> dict:
        target = out or output
        job = work / serial
        job.mkdir()
        request = job / "request.json"
        request.write_text(json.dumps({"source": str(directory / "source" / name), "output_dir": str(target), "work_dir": str(job)}), encoding="utf-8")
        result = job / "result.json"
        subprocess.run([str(backend), str(request), str(result)], check=False, timeout=35, capture_output=True)
        return json.loads(result.read_text(encoding="utf-8"))
    first = run("fixture.ncm", "ncm-1")
    assert first["ok"], first
    ncm_output = Path(first["output"])
    def pcm(path):
        return subprocess.run([str(ffmpeg), "-v", "error", "-i", str(path), "-f", "s16le", "-acodec", "pcm_s16le", "-"], capture_output=True, check=True).stdout
    assert pcm(ncm_output) == pcm(directory / "expected.flac")
    assert ncm_output.with_suffix(".lrc").is_file()
    assert ncm_output.parent == output and "Sonora NCM Fixture" in ncm_output.name
    assert (output / "源文件/fixture.ncm").read_bytes() == (directory / "source/fixture.ncm").read_bytes()
    assert bridge.readable_name(directory / "missing.wav", Path("a" * 32 + ".ncm"), "b" * 32) == "未命名歌曲"
    second = run("fixture.ncm", "ncm-2")
    assert second["ok"] and second["reused"] and second["output"] == first["output"]
    kgm = run("fixture.kgm", "kgm-1")
    assert kgm["ok"], kgm
    assert Path(kgm["output"]).read_bytes() == (directory / "expected.wav").read_bytes()
    assert Path(kgm["output"]).parent == output
    assert (output / "源文件/fixture.kgm").read_bytes() == (directory / "source/fixture.kgm").read_bytes()
    bad = run("broken.ncm", "broken")
    assert not bad["ok"] and bad["error"]
    # Existing, externally changed output must be retained, and get a new publication.
    ncm_output.write_bytes(b"preserve user edited result")
    recovered = run("fixture.ncm", "ncm-3")
    assert recovered["ok"] and recovered["output"] != first["output"]
    assert ncm_output.read_bytes() == b"preserve user edited result"
    assert pcm(Path(recovered["output"])) == pcm(directory / "expected.flac")
    expected = json.loads((directory / "source-hashes.json").read_text(encoding="utf-8"))
    assert all(bridge.digest(directory / "source" / name) == value for name, value in expected.items())
    # 动态输出：output_dir 即源文件所在目录 → 产物落在源旁，且不再往 源文件/ 归档一份。
    source_dir = directory / "source"
    adjacent = run("fixture.kgm", "kgm-adjacent", source_dir)
    assert adjacent["ok"], adjacent
    adjacent_output = Path(adjacent["output"])
    assert adjacent_output.parent == source_dir and adjacent_output.is_file()
    assert not (source_dir / "源文件").exists(), "源目录输出不得再复制归档"
    assert adjacent_output.read_bytes() == (directory / "expected.wav").read_bytes()
    adjacent_again = run("fixture.kgm", "kgm-adjacent-2", source_dir)
    assert adjacent_again["ok"] and adjacent_again["reused"] and adjacent_again["output"] == adjacent["output"]
    report = {"ncm_pcm_equal":True,"kgm_bytes_equal":True,"reused":True,"sidecar":True,
              "damaged_rejected":True,"source_unchanged":True,"existing_output_preserved":True,
              "flat_output":True,"readable_names":True,"source_archive_verified":True,
              "adjacent_output":True,"adjacent_reuse":True}
    (directory / "bridge-results.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    print(json.dumps(report))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    parser.add_argument("--ffmpeg", type=Path, required=True)
    parser.add_argument("--backend", type=Path)
    args = parser.parse_args()
    if not args.directory.exists(): fixtures(args.directory.resolve(), args.ffmpeg.resolve())
    if args.backend: check(args.directory.resolve(), args.backend.resolve(), args.ffmpeg.resolve())
