#!/usr/bin/env python3
"""Feeds a live picture (`stream:`) with frames it makes itself: what any program that has
frames to show does, in a few lines. Run by examples/live-picture.luau as
`stream.open("demo", { spawn = { "python3", "live-feeder.py" } })`; its output is the feed.

The feed is framed (see docs/10-luau-logic.md, *Live pictures*): `PLMS` once, then for each
frame a 21-byte header —data length (u32), kind (`R`: RGBA), width (u32), height (u32),
timestamp in µs (u64), little-endian— and the pixels, rows packed. Only the newest frame is
painted: writing faster than the scene paints just drops frames, never queues them.

    python3 live-feeder.py [width height fps]
"""
import struct
import sys
import time

W, H, FPS = (int(a) for a in sys.argv[1:4]) if len(sys.argv) >= 4 else (320, 180, 30)
out = sys.stdout.buffer
out.write(b"PLMS")
start = time.monotonic()
n = 0
try:
    while True:
        t = time.monotonic() - start
        # A band of colour that slides, and a white bar that crosses it.
        shift = int(t * 120)
        row = bytearray(4 * W)
        for x in range(W):
            v = (x + shift) % W * 255 // W
            row[4 * x:4 * x + 4] = bytes((v, 255 - v, 128, 255))
        bar = int(t * 90) % W
        row[4 * bar:4 * min(W, bar + 12)] = b"\xff" * (4 * (min(W, bar + 12) - bar))
        frame = bytes(row) * H
        out.write(struct.pack("<IBIIQ", len(frame), ord("R"), W, H, int(t * 1e6)))
        out.write(frame)
        out.flush()
        n += 1
        time.sleep(max(0.0, start + n / FPS - time.monotonic()))
except (BrokenPipeError, KeyboardInterrupt):
    pass
