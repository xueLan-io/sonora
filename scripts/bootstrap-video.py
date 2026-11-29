"""Fetch the development prototype SDK only; production uses build-video.py and stage-video.py."""
from pathlib import Path
import argparse
import hashlib
import ipaddress
import json
import re
import socket
import subprocess
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
TAG = "20261020"
ASSET = "mpv-dev-x86_64-20261020-git-6a262d11f6.7z"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--dns-server", help="Optional DNS for this download process only")
    args = parser.parse_args()
    if args.dns_server:
        ipaddress.ip_address(args.dns_server)
        original = socket.getaddrinfo
        cache = {}
        def resolve(host, port, *a, **kw):
            if host not in cache:
                if not re.fullmatch(r"[a-zA-Z0-9.-]+", host):
                    raise ValueError("Invalid host")
                result = subprocess.check_output([
                    "powershell", "-NoProfile", "-Command",
                    f"Resolve-DnsName '{host}' -Type A -Server '{args.dns_server}' -NoHostsFile -DnsOnly | Where-Object IPAddress | Select-Object -First 1 -ExpandProperty IPAddress"
                ], text=True).strip()
                cache[host] = str(ipaddress.ip_address(result))
            return original(cache[host], port, *a, **kw)
        socket.getaddrinfo = resolve
    root = ROOT / "tools/video"
    root.mkdir(parents=True, exist_ok=True)
    request = urllib.request.Request(
        f"https://api.github.com/repos/shinchiro/mpv-winbuild-cmake/releases/tags/{TAG}",
        headers={"User-Agent": "Sonora-video-build"})
    release = json.load(urllib.request.urlopen(request, timeout=40))
    asset = next(a for a in release["assets"] if a["name"] == ASSET)
    archive = root / ASSET
    digest = asset.get("digest", "").removeprefix("sha256:")
    if not re.fullmatch("[0-9a-f]{64}", digest):
        raise RuntimeError("Release has no SHA-256 digest")
    if not archive.is_file() or hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
        download = urllib.request.Request(asset["url"] + "?download=1", headers={"Accept": "application/octet-stream", "User-Agent": "Sonora-video-build"})
        with urllib.request.urlopen(download, timeout=60) as source, archive.open("wb") as output:
            while block := source.read(1024 * 1024):
                output.write(block)
    if hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
        raise RuntimeError("libmpv download checksum mismatch")
    subprocess.run(["C:/Program Files/7-Zip/7z.exe", "x", "-y", str(archive), "-o" + str(root / "sdk")], check=True, stdout=subprocess.DEVNULL)
    dll = next((root / "sdk").rglob("libmpv-2.dll"))
    manifest = {"component": "libmpv", "release": TAG, "mpv_commit": "6a262d11f6",
                "url": asset["browser_download_url"], "archive": ASSET, "archive_sha256": digest,
                "dll": str(dll.relative_to(root)).replace("\\", "/"),
                "dll_sha256": hashlib.sha256(dll.read_bytes()).hexdigest(),
                "sources": "https://github.com/shinchiro/mpv-winbuild-cmake/tree/1f8d2e76255abc48f0456d9be99b4cab9c6566e6",
                "mpv_source": "https://github.com/mpv-player/mpv/tree/6a262d11f6"}
    (root / "prototype-manifest.json").write_text(json.dumps(manifest, indent=2), "utf-8")
    print(json.dumps(manifest))


if __name__ == "__main__":
    main()
