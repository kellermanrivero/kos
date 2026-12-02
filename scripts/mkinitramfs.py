#!/usr/bin/env python3
"""Construye un initramfs cpio (formato newc) de forma determinista.

Uso: mkinitramfs.py salida.cpio raiz/
Empaqueta el contenido de raiz/ (no la carpeta en sí).
"""
import os
import sys
import stat


def entry(name: str, mode: int, data: bytes, ino: int) -> bytes:
    fields = [
        ino, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(name) + 1, 0,
    ]
    head = b"070701" + b"".join(f"{f:08X}".encode() for f in fields)
    out = head + name.encode() + b"\0"
    out += b"\0" * (-len(out) % 4)
    out += data
    out += b"\0" * (-len(out) % 4)
    return out


def main() -> None:
    out_path, root = sys.argv[1], sys.argv[2]
    blobs = []
    ino = 1
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        filenames.sort()
        for d in dirnames:
            full = os.path.join(dirpath, d)
            rel = os.path.relpath(full, root)
            blobs.append(entry(rel, 0o040755, b"", ino))
            ino += 1
        for f in filenames:
            full = os.path.join(dirpath, f)
            rel = os.path.relpath(full, root)
            if f == ".DS_Store" or f.startswith("._"):
                continue
            mode = 0o100755 if os.stat(full).st_mode & stat.S_IXUSR else 0o100644
            with open(full, "rb") as fh:
                blobs.append(entry(rel, mode, fh.read(), ino))
            ino += 1
    blobs.append(entry("TRAILER!!!", 0, b"", 0))
    with open(out_path, "wb") as fh:
        fh.write(b"".join(blobs))
    print(f"{out_path}: {ino - 1} entradas")


if __name__ == "__main__":
    main()
