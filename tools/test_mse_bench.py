"""Run with python -B -m unittest tools.test_mse_bench. No browser or codecs needed."""
import contextlib
from http.client import HTTPConnection
from http.server import ThreadingHTTPServer
import io
import json
from pathlib import Path
import tempfile
import threading
import unittest

if __package__:
    from . import mse_bench as bench
else:
    import mse_bench as bench


class BenchTests(unittest.TestCase):
    def test_timing_omits_poster_and_pauses_but_keeps_real_stalls(self):
        stats = bench.timing([
            (0, 0, 1, 320, 240), (1, 100, 1, 320, 240),
            (1, 5_000_000, 2, 320, 240), (1, 5_016_000, 3, 320, 240),
            (1, 5_020_000, 3, 320, 240), (1, 7_016_000, 5, 640, 480),
            (2, 99_000_000, 30, 320, 240), (2, 99_016_000, 31, 320, 240),
        ])
        self.assertEqual(stats["intervals"], 3)
        self.assertEqual(stats["interval_ms"]["p100"], 2000)
        self.assertEqual(stats["active_interval_s"], 2.032)
        self.assertEqual(stats["serial_skipped"], 1)
        self.assertEqual(stats["serial_skipped_at_resize"], 1)
        self.assertEqual(stats["repeats"], 1)
        self.assertEqual(stats["resolution_switches"], 1)
        self.assertEqual(stats["windows"][0], {"period": 1, "first": 2, "last": 5})

    def test_waiting_time_is_reported_separately(self):
        events = [{"reason": reason, "wall": time} for reason, time in (
            ("prepared", 50), ("playing", 600), ("sample", 850), ("waiting", 1200),
            ("playing", 2200), ("pause", 2450), ("playing", 7000), ("ended", 7050),
            ("done", 8000),
        )]
        result = bench.playback_times(events)
        self.assertEqual(result["first_playing_ms"], 600)
        self.assertEqual(result["playing_ms"], 900)
        self.assertEqual(result["waiting_ms"], 1000)
        self.assertEqual(result["pause_ms"], 4550)

    def test_per_minute_summary_uses_media_time_even_at_double_speed(self):
        rows = [(1, 1_000_000, 2_000_000, 60, 320, 240),
                (1, 1_016_000, 2_033_333, 61, 320, 240),
                (1, 30_000_000, 60_000_000, 1800, 640, 480),
                (1, 30_017_000, 60_033_333, 1801, 640, 480)]
        minutes = bench.callback_minutes(rows)
        self.assertEqual([m["media_start_s"] for m in minutes], [0, 60])
        self.assertEqual([m["interval_ms"]["p100"] for m in minutes], [16, 17])

    def test_trace_matches_frame_ordinals_not_the_window_time_origin(self):
        with tempfile.TemporaryDirectory() as folder, contextlib.redirect_stdout(io.StringIO()):
            folder = Path(folder)
            windows = [{"period": 1, "first": 2, "last": 5},
                       {"period": 2, "first": 20, "last": 21}]
            bench.save(folder / "report.json", {"video_callbacks": {"windows": windows}})
            trace = folder / "trace.csv"
            frames = [(0, 8, 1), (500, 8, 2), (600, 2, 3), (516, 8, 2), (532, 8, 5),
                      (600, 8, 6), (8000, 8, 20), (8016, 8, 21)]
            trace.write_text("elapsed_us,path,serial,width,height\n" + "".join(
                f"{t * 1000},video,{(source << 40) | n},320,240\n"
                for t, source, n in sorted(frames)
            ), encoding="ascii")
            with self.assertRaises(ValueError):
                bench.trace_report(folder, trace, None)
            self.assertEqual(bench.trace_report(folder, trace, 8), 0)
            stats = json.loads((folder / "submissions.json").read_text("utf-8"))
            self.assertEqual(stats["frames"], 4)
            self.assertEqual(stats["serial_skipped"], 2)
            self.assertEqual(stats["interval_ms"]["p100"], 32)
            (folder / "callbacks.csv").write_text("serial,width,height\n2,1280,720\n")
            with self.assertRaisesRegex(ValueError, "dimensions"):
                bench.trace_report(folder, trace, 8)

    def test_unverified_local_assets_are_rejected(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder).resolve()
            for name in bench.FILES:
                (root / name).parent.mkdir(parents=True, exist_ok=True)
                (root / name).write_bytes(b"changed")
            with self.assertRaisesRegex(ValueError, "SHA-256"):
                bench.fixtures(root, False)

    def test_overrun_marker_invalidates_even_an_earlier_playback_window(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            trace = root / "trace.csv"
            trace.write_text(
                "elapsed_us,path,serial,width,height\n"
                "1000,video,1,320,240\n2000,video,2,320,240\n0,incomplete,0,0,0\n",
                encoding="ascii")
            windows = [{"period": 1, "first": 1, "last": 2}]
            bench.save(root / "report.json", {"video_callbacks": {"windows": windows}})
            with self.assertRaisesRegex(ValueError, "Incomplete frame trace"):
                bench.trace_report(root, trace, None)
            self.assertFalse((root / "submissions.json").exists())

    def test_server_has_no_directory_access_and_rejects_foreign_or_repeated_samples(self):
        with tempfile.TemporaryDirectory() as folder, contextlib.redirect_stdout(io.StringIO()):
            run = bench.Run(Path(folder), 60, 2, False, {key: b"fixture" for key in bench.FILES})
            with ThreadingHTTPServer(("127.0.0.1", 0), bench.Handler) as server:
                server.run = run
                thread = threading.Thread(target=server.serve_forever, daemon=True)
                thread.start()

                def request(method, path, body=None, headers=None):
                    conn = HTTPConnection("127.0.0.1", server.server_port, timeout=3)
                    try:
                        conn.request(method, path, body, headers or {})
                        response = conn.getresponse()
                        response.read()
                        return response.status
                    finally:
                        conn.close()

                try:
                    self.assertEqual(request("GET", run.prefix), 200)
                    self.assertEqual(request("GET", run.prefix + "low.mp4"), 200)
                    self.assertEqual(request("GET", "/"), 404)
                    self.assertEqual(request("GET", run.prefix + "other-file"), 404)
                    data = json.dumps(dict(reason="sample", frames=[], seq=0, wall=1, position=1,
                                           period=1, total=31, dropped=0, corrupt=0, changes=1,
                                           waits=0, appended=12, removals=0, buffered=24))
                    endpoint = run.prefix + "report"
                    self.assertEqual(request("POST", endpoint, data, {"Origin": "https://example.org"}), 403)
                    self.assertEqual(request("POST", endpoint, data), 204)
                    self.assertEqual(request("POST", endpoint, data), 400)
                    self.assertEqual(len(run.events), 1)
                finally:
                    server.shutdown()
                    thread.join()


if __name__ == "__main__":
    unittest.main()
