"""Offline regression tests for tools/test262.py. No Test262 archive needed."""
import unittest

if __package__:
    from . import test262
else:
    import test262


def case(body, meta=""):
    return "/*---\n" + meta + "\n---*/\n" + body


class MetadataTests(unittest.TestCase):
    def test_retrying_skips_selects_whole_files_without_changing_budget_retries(self):
        report = [
            "path\tmode\tstatus\n",
            "a.js\tskip\thost hook\n",
            "b.js\tdefault\tPASS\n",
            "b.js\tstrict\tinstruction budget\n",
            "c.js\tmodule\tPASS\n",
            "d.js\tskip\tunsupported flags\n",
        ]
        self.assertEqual(test262.retry_selection(report, True), {"a.js": None, "d.js": None})
        self.assertEqual(test262.retry_selection(report, False), {"b.js": {"strict"}})

    def test_parse_negative_does_not_need_runtime_hooks_or_harness(self):
        meta = ("flags: [generated]\nincludes: [unused.js]\n"
                "negative:\n  phase: parse\n  type: SyntaxError")
        source = case("$DONOTEVALUATE(); function f(...rest = []) {} $DONE(); $262.gc();", meta)
        self.assertEqual(test262.metadata(source), ("parse", "SyntaxError", [], ("default", "strict")))

    def test_negative_module_keeps_the_module_grammar(self):
        meta = "flags: [module]\nnegative:\n  phase: parse\n  type: SyntaxError"
        self.assertEqual(test262.metadata(case("export default ;", meta), include_modules=True),
                         ("parse", "SyntaxError", [], ("module",)))

    def test_supported_host_members_also_work_in_helpers(self):
        for body in ["$262.createRealm().global", "$262.global", "$262.evalScript('1')",
                     "if ($262) $262.detachArrayBuffer(buffer);", "$262.agent.monotonicNow()"]:
            with self.subTest(body=body):
                self.assertFalse(test262.UNSUPPORTED_HOST.search(body))
                self.assertEqual(test262.metadata(case(body))[0], "normal")

    def test_runtime_still_requires_supported_hooks_and_async_flag(self):
        for body in ["$262.gc()", "$262.createRealmExtra()", "$262 . IsHTMLDDA", "$DONE()"]:
            with self.subTest(body=body), self.assertRaisesRegex(ValueError, "host hook"):
                test262.metadata(case(body))
        result = test262.metadata(case("$DONE()", "flags: [async]"), include_async=True)
        self.assertEqual(result[0], "async")
        self.assertIn("doneprintHandle.js", result[2])


if __name__ == "__main__":
    unittest.main()
