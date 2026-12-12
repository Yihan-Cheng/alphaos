#!/usr/bin/env python3
"""Create independent auxiliary data volumes for both contest architectures."""

import os
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SECTOR_SIZE = 512
VOLUME_SECTORS = 32768
VOLUMES = ((2048, "MEDIA"), (2048 + VOLUME_SECTORS, "TRANSFER"))
OUTPUTS = ("disk.img", "disk-la.img")


def main():
    missing = [ROOT / name for name in OUTPUTS if not (ROOT / name).exists()]
    if not missing:
        return
    mkfs = shutil.which("mkfs.fat")
    if mkfs is None:
        raise SystemExit("mkfs.fat is required for the auxiliary disk (package dosfstools)")

    with tempfile.TemporaryDirectory(prefix=".aux-disk-", dir=ROOT) as directory:
        temporary = Path(directory)
        base = temporary / "media.img"
        mbr = bytearray(SECTOR_SIZE)
        for index, (start, _label) in enumerate(VOLUMES):
            struct.pack_into("<B3sB3sII", mbr, 446 + index * 16,
                             0, b"\xfe\xff\xff", 0x06, b"\xfe\xff\xff",
                             start, VOLUME_SECTORS)
        mbr[510:] = b"\x55\xaa"
        with base.open("wb") as image:
            image.truncate((VOLUMES[-1][0] + VOLUME_SECTORS) * SECTOR_SIZE)
            image.write(mbr)
            for start, label in VOLUMES:
                volume = temporary / f"{label}.img"
                with volume.open("wb") as file:
                    file.truncate(VOLUME_SECTORS * SECTOR_SIZE)
                subprocess.run([mkfs, "-F", "16", "--invariant", "-n", label, volume], check=True)
                image.seek(start * SECTOR_SIZE)
                with volume.open("rb") as file:
                    shutil.copyfileobj(file, image)

        for path in missing:
            copy = temporary / path.name
            shutil.copyfile(base, copy)
            try:
                os.link(copy, path)
            except FileExistsError:
                # A concurrent build already installed this artifact.
                continue


if __name__ == "__main__":
    main()
