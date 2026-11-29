"""Install a private MSYS2/UCRT64 build toolchain, without changing system PATH."""
from pathlib import Path
import hashlib
import os
import subprocess

ROOT = Path(__file__).resolve().parents[1]
CACHE = Path(os.environ["LOCALAPPDATA"]) / "SonoraMediaBuild-v1"
MSYS = CACHE / "msys64"
PACKAGES = ["make", "diffutils", "mingw-w64-ucrt-x86_64-gcc", "mingw-w64-ucrt-x86_64-nasm", "mingw-w64-ucrt-x86_64-pkgconf", "mingw-w64-ucrt-x86_64-meson", "mingw-w64-ucrt-x86_64-ninja", "mingw-w64-ucrt-x86_64-python-jinja", "mingw-w64-ucrt-x86_64-vulkan-headers"]

def environment():
    env = os.environ.copy()
    env.update(MSYSTEM="UCRT64", CHERE_INVOKING="1", MSYS2_PATH_TYPE="strict")
    env["PATH"] = str(MSYS / "usr/bin") + os.pathsep + str(Path(os.environ["SystemRoot"]) / "System32")
    return env

if __name__ == "__main__":
    archive = ROOT / "tools/media-build/downloads/msys2-base-x86_64-20260927.tar.xz"
    assert hashlib.file_digest(archive.open("rb"), "sha256").hexdigest() == "ea2f31a0b6ade63914ce441ffb022f0f6aa96982bfefa2326460a26d5fb01322"
    CACHE.mkdir(exist_ok=True)
    if not (MSYS / "usr/bin/bash.exe").exists():
        subprocess.run([str(Path(os.environ["SystemRoot"]) / "System32/tar.exe"), "-xf", str(archive), "-C", str(CACHE)], check=True)
    # Use the official mirror service, including cryptographic package verification.
    mirror = MSYS / "etc/pacman.d/mirrorlist.mingw"
    mirror.write_text("Server = https://mirrors.tuna.tsinghua.edu.cn/msys2/mingw/$repo\nServer = https://repo.msys2.org/mingw/$repo\n", "utf-8")
    (MSYS / "etc/pacman.d/mirrorlist.msys").write_text("Server = https://mirrors.tuna.tsinghua.edu.cn/msys2/msys/$arch\nServer = https://repo.msys2.org/msys/$arch\n", "utf-8")
    command = "pacman -Sy --noconfirm --needed " + " ".join(PACKAGES)
    subprocess.run([str(MSYS / "usr/bin/bash.exe"), "-lc", command], cwd=CACHE, env=environment(), check=True)
    subprocess.run([str(MSYS / "usr/bin/bash.exe"), "-lc", "pacman -Q"], cwd=CACHE, env=environment(), check=True, stdout=(ROOT / "tools/media-build/toolchain-packages.txt").open("w", encoding="utf-8"))
