import unittest

from navigation_bench import CHALLENGE, PAGES, chrome_events, summary


def event(name, ts, nav="first", frame="top", main=True):
    data = {"navigationId": nav, "isOutermostMainFrame": main,
            "documentLoaderURL": "https://example.org/"}
    return {"ts": ts, "name": name, "args": {"frame": frame, "data": data}}


class NavigationTest(unittest.TestCase):
    def test_home_and_player_are_distinct_targets(self):
        self.assertEqual(PAGES["youtube-home"], "https://www.youtube.com/")
        self.assertTrue(PAGES["youtube"].startswith(PAGES["youtube-home"] + "watch?"))

    def test_empty_provisional_document_on_renderer_change(self):
        provisional = event("navigationStart", 2000, nav="other")
        provisional["args"]["data"]["documentLoaderURL"] = ""
        trace = [event("navigationStart", 1000), provisional, event("responseEnd", 3000, nav=None),
                 event("domContentLoadedEventEnd", 3100, nav=None),
                 event("responseEnd", 45000, nav=None), event("firstPaint", 70000),
                 event("domContentLoadedEventEnd", 81500, nav=None), event("loadEventEnd", 93000)]
        self.assertEqual(chrome_events(trace, "https://example.org"),
                         {"responseEnd": 44, "firstPaint": 69,
                          "domContentLoadedEventEnd": 80.5, "loadEventEnd": 92})

    def test_ignore_subframes_other_navigations_and_late_events(self):
        timeline = [
            event("navigationStart", 1000, main=False, frame="ad"),
            event("navigationStart", 2300),
            event("responseStart", 2400, frame="ad"),
            event("firstPaint", 2700, nav="old"),
            event("firstPaint", 23000),
            event("firstPaint", 25000),
            event("domContentLoadedEventEnd", 23600),
            event("navigationStart", 26500, nav="second"),
            event("loadEventEnd", 29500),
        ]
        self.assertEqual(chrome_events(reversed(timeline), "https://example.org"),
                         {"firstPaint": 20.7, "domContentLoadedEventEnd": 21.3})
        with self.assertRaises(ValueError):
            chrome_events(timeline, "https://example.net/")

    def test_report_keeps_samples_separate_and_excludes_challenges(self):
        self.assertTrue(CHALLENGE.search("Подтвердите, что вы не робот"))
        row = {"page": "x", "engine": "chrome", "visit": "disk", "title": "page",
               "ms": {"loadEventEnd": 7, "firstPaint": 1}}
        result = summary([row, dict(row, ms={"firstPaint": 2}),
                          dict(row, challenge=True), dict(row, problem="timeout"),
                          dict(row, visit="cold")])
        self.assertEqual(len(result), 2)
        self.assertEqual(result[0]["samples"], {"loadEventEnd": 1, "firstPaint": 2})
        self.assertEqual(result[0]["median_ms"]["firstPaint"], 1.5)


if __name__ == "__main__":
    unittest.main()
