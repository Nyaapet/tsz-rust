"""Replay synthetic spelling controls over the private handwriting worker protocol."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import math
import socket
from time import monotonic

GLYPHS = {
    "n": [(1, 2), (1, 19), (1, 9), (5, 4), (10, 2), (15, 4), (17, 9), (17, 19)],
    "u": [(1, 2), (1, 13), (3, 18), (7, 20), (12, 19), (17, 13), (17, 2), (17, 20)],
    "m": [(1, 2), (1, 20), (1, 9), (4, 4), (8, 2), (12, 4), (14, 9), (14, 20), (14, 9),
          (17, 4), (21, 2), (25, 4), (28, 9), (28, 20)],
    "b": [(1, -9), (1, 20), (1, 10), (5, 5), (10, 3), (15, 5), (17, 10), (15, 16),
          (10, 20), (5, 19), (1, 16)],
    "e": [(1, 11), (12, 9), (15, 6), (13, 3), (8, 2), (4, 5), (1, 10), (2, 16), (6, 19),
          (12, 20), (17, 17)],
    "r": [(1, 3), (1, 20), (1, 10), (4, 5), (8, 3), (13, 5)],
}


def sample(text):
    time = 0
    left = 20
    strokes = []
    for letter in text:
        points = GLYPHS[letter]
        stroke = []
        for i, ((x0, y0), (x1, y1)) in enumerate(zip(points, points[1:])):
            steps = max(2, math.ceil(math.hypot(x1 - x0, y1 - y0) / 2))
            for j in range(steps + (i == len(points) - 2)):
                stroke.append({
                    "x": round(left + 3 * (x0 + (x1 - x0) * j / steps), 2),
                    "y": round(60 + 3 * (y0 + (y1 - y0) * j / steps), 2),
                    "t": time,
                })
                time += 8
        strokes.append(stroke)
        left += 3 * (max(x for x, _ in points) + 4)
        time += 60
    return {"strokes": strokes}


def request(port, payload):
    with socket.create_connection(("127.0.0.1", port), timeout=3) as sock:
        sock.sendall(json.dumps(payload).encode() + b"\n")
        with sock.makefile("rb") as response:
            return json.loads(response.readline(4097))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, default=18767)
    args = parser.parse_args()
    assert request(args.port, {"ping": True}) == {"ok": True}

    def replay(written):
        start = monotonic()
        response = request(args.port, sample(written))
        return written, response.get("text"), (monotonic() - start) * 1000

    with ThreadPoolExecutor(max_workers=8) as pool:
        results = list(pool.map(replay, ["nunber", "number"] * 4))
    for written in ("nunber", "number"):
        outputs = sorted({str(output) for label, output, _ in results if label == written})
        print(f"{written} -> {outputs}")
    print(f"8 requests, slowest {max(ms for _, _, ms in results):.0f} ms")
    if any(label != output for label, output, _ in results):
        raise SystemExit("The worker changed a control spelling")


if __name__ == "__main__":
    main()
