"""Generate PNG fixtures and measure two Rust client actors over pinned loopback TLS."""
import struct
import subprocess
import tempfile
import zlib
from pathlib import Path


def chunk(kind, data):
    return (struct.pack(">I", len(data)) + kind + data
            + struct.pack(">I", zlib.crc32(kind + data)))


with tempfile.TemporaryDirectory() as directory:
    width, height = 3840, 2160
    # An RGB test chart with a different PNG text chunk on every copy.
    header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    pixels = bytearray()
    for y in range(height):
        pixels.append(0)
        for x in range(0, width, 16):
            pixels.extend(bytes((x // 16, y // 9, (x + y) % 256)) * 16)
    encoded = chunk(b"IDAT", zlib.compress(pixels, 1))
    for number in range(11):
        png = (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
               + chunk(b"tEXt", b"Frame\0%02d" % number) + encoded + chunk(b"IEND", b""))
        (Path(directory) / f"{number}.png").write_bytes(png)
    print(f"PNG {width}x{height}, {len(png)} bytes", flush=True)
    subprocess.run(["cargo", "run", "--release", "--locked", "-p", "sc-client",
                    "--example", "loopback", "--", directory], check=True)
