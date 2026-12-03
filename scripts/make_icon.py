"""Draw the ZepLao icon (flat blue rounded square + white geometric Z, no shadow).
Pure Python, no Pillow. Writes src/assets/app_icon.png (512) and app_icon.ico (16..256)."""
import math, struct, zlib, pathlib, sys

BG = (0x00, 0x68, 0xFF)
FG = (0xFF, 0xFF, 0xFF)

def z_polygon(small):
    # Z box and stroke, in unit coordinates. Small sizes get a fatter stroke to stay legible.
    L, R, T, B = (0.25, 0.75, 0.25, 0.75) if small else (0.285, 0.715, 0.275, 0.725)
    t = 0.15 if small else 0.115
    # Horizontal width of the diagonal so its perpendicular thickness ~= 1.15 * t.
    want = t * 1.15
    dx = want
    for _ in range(50):
        vx, vy = (R - L) - dx, (B - T) - 2 * t
        dx = want * math.hypot(vx, vy) / vy
    return [(L, T), (R, T), (R, T + t), (L + dx, B - t), (R, B - t), (R, B),
            (L, B), (L, B - t), (R - dx, T + t), (L, T + t)]

def inside_poly(x, y, poly):
    c = False
    n = len(poly)
    for i in range(n):
        x1, y1 = poly[i]; x2, y2 = poly[(i + 1) % n]
        if (y1 > y) != (y2 > y) and x < (x2 - x1) * (y - y1) / (y2 - y1) + x1:
            c = not c
    return c

def inside_rrect(x, y, m, r):
    lo, hi = m, 1 - m
    if x < lo or x > hi or y < lo or y > hi:
        return False
    cx = min(max(x, lo + r), hi - r); cy = min(max(y, lo + r), hi - r)
    return (x - cx) ** 2 + (y - cy) ** 2 <= r * r

def render(size):
    small = size <= 32
    poly = z_polygon(small)
    margin = 0.0 if small else 0.03
    radius = 0.22
    ss = 4 if size <= 64 else 3
    rows = []
    for py in range(size):
        row = bytearray()
        for px in range(size):
            bg = fg = 0
            for sy in range(ss):
                for sx in range(ss):
                    x = (px + (sx + 0.5) / ss) / size
                    y = (py + (sy + 0.5) / ss) / size
                    if inside_rrect(x, y, margin, radius):
                        bg += 1
                        if inside_poly(x, y, poly):
                            fg += 1
            n = ss * ss
            a = bg / n
            if bg == 0:
                row += b"\0\0\0\0"; continue
            f = fg / bg
            col = [round(BG[i] * (1 - f) + FG[i] * f) for i in range(3)]
            row += bytes(col + [round(a * 255)])
        rows.append(bytes(row))
    return rows

def png(size, rows):
    raw = b"".join(b"\0" + r for r in rows)
    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))

out = pathlib.Path(sys.argv[1])
pngs = {}
for s in (16, 20, 24, 32, 40, 48, 64, 128, 256, 512):
    pngs[s] = png(s, render(s))
(out / "app_icon.png").write_bytes(pngs[512])
sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
header = struct.pack("<HHH", 0, 1, len(sizes))
offset = 6 + 16 * len(sizes)
dirs = b""; blobs = b""
for s in sizes:
    d = pngs[s]
    dirs += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(d), offset + len(blobs))
    blobs += d
(out / "app_icon.ico").write_bytes(header + dirs + blobs)
print("ok")
