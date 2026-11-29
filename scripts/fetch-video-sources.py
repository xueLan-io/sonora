"""Pin and fetch the small LGPL video runtime's complete source inputs."""
from pathlib import Path
import argparse
import hashlib
import json
import socket
import subprocess
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
SOURCES = [
    ("mpv", "mpv-player/mpv", "6a262d11f6"),
    ("libplacebo", "haasn/libplacebo", "v7.360.1"),
    ("libass", "libass/libass", "0.17.4"),
    ("freetype", "freetype/freetype", "VER-2-14-1"),
    ("harfbuzz", "harfbuzz/harfbuzz", "12.0.0"),
    ("fribidi", "fribidi/fribidi", "v1.0.16"),
]


def process_dns(server):
    import ipaddress
    ipaddress.ip_address(server)
    original = socket.getaddrinfo
    cache = {}
    def resolve(host, port, *args, **kwargs):
        if host not in cache:
            cache[host] = subprocess.check_output([
                "powershell", "-NoProfile", "-Command",
                f"Resolve-DnsName '{host}' -Type A -Server '{server}' -NoHostsFile -DnsOnly | Where-Object IPAddress | Select-Object -First 1 -ExpandProperty IPAddress"
            ], text=True).strip()
            ipaddress.ip_address(cache[host])
        return original(cache[host], port, *args, **kwargs)
    socket.getaddrinfo = resolve


def download(url):
    print("Fetching " + url, flush=True)
    return urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": "Sonora-video-build"}), timeout=60).read()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dns-server")
    args = parser.parse_args()
    if args.dns_server:
        process_dns(args.dns_server)
    directory = ROOT / "tools/video-build"
    (directory / "downloads").mkdir(parents=True, exist_ok=True)
    lock_path = directory / "sources.lock.json"
    existing = json.loads(lock_path.read_text("utf-8")) if lock_path.exists() else []
    lock = []
    for name, repo, ref in SOURCES:
        source = next((s for s in existing if s["name"] == name and s["ref"] == ref), None)
        if source is None:
            commit = json.loads(download(f"https://api.github.com/repos/{repo}/commits?sha={ref}&per_page=1"))[0]["sha"]
            source = {"name": name, "repository": f"https://github.com/{repo}", "ref": ref, "commit": commit,
                      "archive": f"{name}-{commit}.tar.gz", "url": f"https://codeload.github.com/{repo}/tar.gz/{commit}"}
        path = directory / "downloads" / source["archive"]
        if not path.exists():
            data = download(source["url"])
            path.write_bytes(data)
        digest = hashlib.file_digest(path.open("rb"), "sha256").hexdigest()
        if source.get("sha256") and source["sha256"] != digest:
            raise RuntimeError(f"Video source checksum mismatch: {name}")
        source.update(sha256=digest, bytes=path.stat().st_size)
        lock.append(source)
        lock_path.write_text(json.dumps(lock, indent=2) + "\n", "utf-8")
        print(name, source["commit"], path.stat().st_size, flush=True)
    # libass's charset conversion links libiconv; build it from this source too.
    source = next((s for s in existing if s["name"] == "libiconv"), None)
    if source is None:
        source = {"name": "libiconv", "ref": "1.18", "commit": "release-1.18",
                  "archive": "libiconv-1.18.tar.gz", "url": "https://ftp.gnu.org/pub/gnu/libiconv/libiconv-1.18.tar.gz"}
    path = directory / "downloads" / source["archive"]
    if not path.exists():
        path.write_bytes(download(source["url"]))
    digest = hashlib.file_digest(path.open("rb"), "sha256").hexdigest()
    if source.get("sha256") and source["sha256"] != digest:
        raise RuntimeError("Video source checksum mismatch: libiconv")
    source.update(sha256=digest, bytes=path.stat().st_size)
    lock.append(source)
    lock_path.write_text(json.dumps(lock, indent=2) + "\n", "utf-8")


if __name__ == "__main__":
    main()
