#!/usr/bin/env python3
"""Run the ext4 cache/truncate guest on a disposable disk, then inspect disk bytes."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess as sp
import tempfile


def run(*cmd, **kwargs):
    return sp.run([str(x) for x in cmd], check=True, capture_output=True, **kwargs)


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arch", choices=["rv", "la"], required=True)
    parser.add_argument("--kernel", type=Path, required=True)
    parser.add_argument("--cc", required=True, help="static musl C compiler")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=False)
    kernel = args.kernel.resolve()
    source = Path(__file__).resolve().parents[1] / "tests/guest/ext4_cache_truncate.c"
    qemu = "qemu-system-" + {"rv": "riscv64", "la": "loongarch64"}[args.arch]
    rec = {"arch": args.arch, "kernel_sha256": sha(kernel),
           "source_sha256": sha(source), "qemu": run(qemu, "--version").stdout.decode().splitlines()[0]}
    with tempfile.TemporaryDirectory(dir=args.out) as tmp:
        tmp = Path(tmp)
        tree = tmp / "root"
        tree.mkdir()
        build = [args.cc, "-static", "-no-pie", "-Wall", "-Wextra", "-Werror", "-Os",
                 "-o", str(tree / "init"), str(source)]
        run(*build)
        rec["compile"] = build
        rec["guest_sha256"] = sha(tree / "init")
        seed = bytearray(b"A" * 8192)
        seed[4094:4099] = b"DEFGH"
        (tree / "seed").write_bytes(seed)
        disk = tmp / "disk.img"
        with disk.open("wb") as stream:
            stream.truncate(32 * 1024 * 1024)
        run("mke2fs", "-q", "-F", "-t", "ext4", "-b", "4096", "-O",
            "^metadata_csum,^64bit,^orphan_file", "-d", tree, disk)
        cmd = [qemu, "-M", "virt", "-m", "1G", "-smp", "1", "-kernel", str(kernel),
               "-nographic", "-monitor", "none", "-no-reboot", "-rtc", "base=utc",
               "-drive", f"file={disk},if=none,format=raw,id=x", "-netdev", "user,id=n"]
        if args.arch == "rv":
            cmd += ["-bios", "default", "-device", "virtio-blk-device,drive=x,bus=virtio-mmio-bus.0",
                    "-device", "virtio-net-device,netdev=n"]
        else:
            cmd += ["-device", "virtio-blk-pci,drive=x", "-device", "virtio-net-pci,netdev=n"]
        rec["command"] = cmd
        logfile = args.out / "serial.log"
        with logfile.open("wb") as serial:
            try:
                proc = sp.run(cmd, stdin=sp.DEVNULL, stdout=serial, stderr=sp.STDOUT, timeout=45)
                rec["qemu_exit"] = proc.returncode
            except sp.TimeoutExpired:
                rec["qemu_exit"] = None
        raw = logfile.read_text(errors="replace")
        rec["checks"] = {name: flag for flag, name in re.findall(r"CHECK (PASS|FAIL) ([a-z-]+)", raw)}
        rec["end"] = re.findall(r"PROBE_END checks=(\d+) failed=(\d+)", raw)
        rec["panic"] = "panicked" in raw or "kernel panic" in raw.lower()
        expected = bytearray(8193)
        expected[:2] = b"fi"
        expected[4093:4095] = b"se"
        expected[8192] = ord("X")
        seed = bytearray(b"A" * 4096 + b"\0" * 4096)
        seed[4094:4096] = b"Dz"
        rec["persisted"] = {}
        for name, wanted in [("durable", b"saved"), ("data", expected), ("seed", seed)]:
            data = run("debugfs", "-R", "cat /" + name, disk).stdout
            (args.out / (name + ".bin")).write_bytes(data)
            rec["persisted"][name] = {"exact": data == wanted, "bytes": len(data)}
    rec["pass"] = (rec["qemu_exit"] == 0 and not rec["panic"] and rec["end"] == [("34", "0")]
                   and len(rec["checks"]) == 34 and all(v == "PASS" for v in rec["checks"].values())
                   and all(v["exact"] for v in rec["persisted"].values()))
    (args.out / "result.json").write_text(json.dumps(rec, indent=2) + "\n")
    print(json.dumps({k: rec[k] for k in ["arch", "end", "persisted", "pass"]}))
    return 0 if rec["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
