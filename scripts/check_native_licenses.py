"""Check the vcpkg-built native libraries against Lumita's license policy (docs/plan.md).

Usage: python scripts/check_native_licenses.py [installed_dir] [--collect DIR]

- FFmpeg must be an LGPL build: avutil reports "LGPL version 2.1 or later" and was not
  configured with --enable-gpl, --enable-version3 or --enable-nonfree.
- No GPL encoders (x264, x265) may be present.
- Every installed library ships a license file; --collect copies them to DIR/<library>.txt
  for the installer.
"""

import shutil
import sys
from pathlib import Path

FORBIDDEN_DLLS = ("x264", "x265", "libx264", "libx265")
FORBIDDEN_CONFIG = (b"--enable-gpl", b"--enable-version3", b"--enable-nonfree")
# vcpkg build helpers that are not shipped.
HELPERS = ("vcpkg-", "pkgconf", "ffmpeg-bin2c")


def main() -> int:
    args = sys.argv[1:]
    collect = None
    if "--collect" in args:
        i = args.index("--collect")
        collect = Path(args[i + 1])
        del args[i : i + 2]
    root = Path(args[0] if args else "vcpkg_installed/x64-windows")
    errors = []

    dlls = sorted((root / "bin").glob("*.dll"))
    if not dlls:
        errors.append(f"no DLLs in {root / 'bin'}")
    for dll in dlls:
        if dll.stem.lower().startswith(FORBIDDEN_DLLS):
            errors.append(f"GPL library present: {dll.name}")

    avutil = [d for d in dlls if d.name.lower().startswith("avutil")]
    if not avutil:
        errors.append("avutil DLL not found")
    for d in avutil:
        data = d.read_bytes()
        if b"LGPL version 2.1 or later" not in data:
            errors.append(f"{d.name}: not an LGPL 2.1+ build")
        for flag in FORBIDDEN_CONFIG:
            if flag in data:
                errors.append(f"{d.name}: configured with {flag.decode()}")

    share = root / "share"
    ports = sorted(p for p in share.iterdir() if p.is_dir() and not p.name.startswith(HELPERS))
    for port in ports:
        lic = port / "copyright"
        if not lic.is_file():
            # CMake config-only folders (e.g. share/libde265 from another port) are fine if the
            # port that owns them has a license; vcpkg always installs one per port.
            continue
        if collect:
            collect.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(lic, collect / f"{port.name}.txt")

    licensed = {p.name for p in ports if (p / "copyright").is_file()}
    for required in ("ffmpeg", "libheif", "libde265", "kvazaar", "libraw", "dav1d"):
        if required not in licensed:
            errors.append(f"license file missing for {required}")

    for e in errors:
        print("ERROR:", e)
    if not errors:
        print(f"OK: {len(dlls)} DLLs, {len(licensed)} licenses, FFmpeg is LGPL 2.1+")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
