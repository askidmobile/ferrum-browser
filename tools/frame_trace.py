"""Report unique NV12 submissions captured with FERRUM_FRAME_TRACE=1.

Run this against ferrum-frames-<pid>.csv in the test working directory.
The timestamps are recorded after Present, not at monitor scanout. Repeated
UI paints of a paused frame do not count as new video. Use --start and --end
to specify the playback interval in seconds from window creation. No gaps
inside that interval are discarded, including stalls and user pauses.
Serial gaps count already published frames not seen in this trace. They
can include deliberate changes of presentation mode, not decoder drops.
FERRUM_FRAME_TRACE_IO=1 also records writes taking at least 16 ms in a
separate ferrum-frames-<pid>.io.log. An overrun invalidates the entire CSV,
even if it happens outside the requested playback interval.
"""
import argparse
import csv
import json
from math import ceil
from pathlib import Path


def read_frames(path):
    with path.open(encoding="ascii", newline="") as stream:
        previous = None
        for row in csv.DictReader(stream):
            if row.get("path") == "incomplete":
                raise ValueError(f"Incomplete frame trace in {path} (queue overrun or write error)")
            if not row.get("height"):  # A partial final row during live playback.
                continue
            current = (int(row["serial"]), int(row["width"]), int(row["height"]))
            if current[0] and current != previous:
                yield int(row["elapsed_us"]), current, row["path"]
                previous = current


def summarize(frames, start=0.0, end=float("inf")):
    frames = [(time, key, mode) for time, key, mode in frames if start * 1e6 <= time <= end * 1e6]
    if len(frames) < 2:
        return {"frames": len(frames), "fps": None}
    elapsed = (frames[-1][0] - frames[0][0]) / 1e6
    gaps = [(b[0] - a[0], a[0]) for a, b in zip(frames, frames[1:])]
    gaps.sort()
    # The decoder packs the player identifier into the upper 24 bits.
    # Switching players must not count as millions of missing frames.
    serial_deltas = [b[1][0] - a[1][0] for a, b in zip(frames, frames[1:])
                     if a[1][0] >> 40 == b[1][0] >> 40]
    return {
        "first_s": round(frames[0][0] / 1e6, 3),
        "last_s": round(frames[-1][0] / 1e6, 3),
        "frames": len(frames),
        "sources": len({key[0] >> 40 for _, key, _ in frames}),
        "serial_skipped": sum(max(0, delta - 1) for delta in serial_deltas),
        "serial_reversed": sum(delta < 0 for delta in serial_deltas),
        "fps": round(len(gaps) / elapsed, 3) if elapsed else None,
        "video_only": sum(mode == "video" for _, _, mode in frames),
        "resolutions": sorted({f"{key[1]}x{key[2]}" for _, key, _ in frames}),
        "interval_ms": {f"p{p}": gaps[ceil(len(gaps) * p / 100) - 1][0] / 1000
                        for p in (50, 95, 99, 100)},
        "gaps_over_ms": {ms: sum(g > ms * 1000 for g, _ in gaps)
                         for ms in (25, 50, 100, 250, 1000)},
        "longest": [{"at_s": round(t / 1e6, 3), "ms": g / 1000}
                    for g, t in reversed(gaps[-5:])],
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("trace", type=Path)
    parser.add_argument("--start", type=float, default=0.)
    parser.add_argument("--end", type=float, default=float("inf"))
    args = parser.parse_args()
    if not (0 <= args.start < args.end):
        parser.error("expected 0 <= start < end")
    try:
        print(json.dumps(summarize(read_frames(args.trace), args.start, args.end), indent=2))
    except (OSError, ValueError) as exc:
        parser.error(str(exc))
