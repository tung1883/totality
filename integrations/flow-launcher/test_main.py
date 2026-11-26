"""Tests for the Flow Launcher plugin. Run:  python test_main.py
The mapping tests feed JSON-RPC requests to `handle` with a fake Totality. The live test (skipped unless Totality is running)
uses the real pipe; it only searches, it never opens anything."""
import json
import os
import subprocess
import sys
import unittest

sys.path.insert(0, os.path.dirname(__file__))
import main  # noqa: E402

HIT = {"location": "pc:C:", "path": "Users/x/Docs/report final.pdf", "fullpath": "C:\\Users\\x\\Docs\\report final.pdf",
       "name": "report final.pdf", "is_dir": False, "size": 10, "mtime": 0}
DIR = {"location": "pc:D:", "path": "Games/reports", "fullpath": "D:\\Games\\reports", "name": "reports", "is_dir": True, "size": 0, "mtime": 0}


class Fake:
    def __init__(self, answer):
        self.answer, self.sent = answer, []

    def __call__(self, req):
        self.sent.append(req)
        if isinstance(self.answer, Exception):
            raise self.answer
        return self.answer


class Mapping(unittest.TestCase):
    def test_query_maps_hits_to_results(self):
        f = Fake({"ok": True, "total": 2, "hits": [HIT, DIR]})
        r = main.handle({"method": "query", "parameters": ["report"]}, send=f)["result"]
        self.assertEqual(f.sent[0]["op"], "search")
        self.assertEqual(f.sent[0]["q"], "report")
        self.assertEqual([x["Title"] for x in r], ["report final.pdf", "reports\\"])
        self.assertEqual(r[0]["SubTitle"], "C:\\Users\\x\\Docs")
        self.assertEqual(r[0]["JsonRPCAction"], {"method": "open_item", "parameters": ["pc:C:", "Users/x/Docs/report final.pdf"]})
        self.assertEqual(r[0]["ContextData"][2], HIT["fullpath"])
        self.assertGreater(r[0]["Score"], r[1]["Score"])  # Totality's order is kept

    def test_empty_query_and_no_hits_and_errors(self):
        f = Fake({"ok": True, "hits": []})
        self.assertEqual(main.handle({"method": "query", "parameters": [""]}, send=f)["result"][0]["Title"], "Search with Totality")
        self.assertEqual(f.sent, [])  # an empty box does not hit the pipe
        self.assertEqual(main.handle({"method": "query", "parameters": ["zzz"]}, send=f)["result"][0]["Title"], "No matches")
        r = main.handle({"method": "query", "parameters": ["x"]}, send=Fake(main.BlockNotRunning("gone")))["result"]
        self.assertEqual(r[0]["Title"], "Totality is not running")
        r = main.handle({"method": "query", "parameters": ["x"]}, send=Fake({"ok": False, "error": "too many requests"}))["result"]
        self.assertEqual((r[0]["Title"], r[0]["SubTitle"]), ("Totality could not search", "too many requests"))

    def test_context_menu_and_actions(self):
        menu = main.handle({"method": "context_menu", "parameters": ["pc:C:", "a/b.txt", "C:\\a\\b.txt", False]})["result"]
        self.assertEqual([m["Title"] for m in menu], ["Show in Explorer", "Copy path", "Show in Totality"])
        for method, op in [("open_item", "open"), ("reveal_item", "reveal"), ("show_in_block", "showitem")]:
            f = Fake({"ok": True})
            self.assertEqual(main.handle({"method": method, "parameters": ["pc:C:", "a/b.txt"]}, send=f), {})
            self.assertEqual(f.sent, [{"v": 1, "op": op, "location": "pc:C:", "path": "a/b.txt"}])
        copied = []
        main.handle({"method": "copy_path", "parameters": ["C:\\a\\b.txt"]}, clip=copied.append)
        self.assertEqual(copied, ["C:\\a\\b.txt"])
        # an action while Totality is down does not crash
        self.assertEqual(main.handle({"method": "open_item", "parameters": ["pc:C:", "x"]}, send=Fake(main.BlockNotRunning("x"))), {})

    def test_script_entry_point_speaks_json_rpc(self):
        out = subprocess.run([sys.executable, os.path.join(os.path.dirname(__file__), "main.py"), json.dumps({"method": "query", "parameters": ["report"]})], capture_output=True, text=True, timeout=20).stdout
        r = json.loads(out)["result"]
        self.assertTrue(r and "Title" in r[0])  # a hit, or the "Totality is not running" item: always a valid result list

    def test_plugin_json(self):
        p = json.load(open(os.path.join(os.path.dirname(__file__), "plugin.json")))
        for k in ["ID", "ActionKeyword", "Name", "Description", "Author", "Version", "Language", "IcoPath", "ExecuteFileName"]:
            self.assertIn(k, p)
        self.assertEqual((p["Language"], p["ExecuteFileName"]), ("python", "main.py"))
        self.assertTrue(os.path.exists(os.path.join(os.path.dirname(__file__), p["IcoPath"].replace("\\", os.sep))))


def block_running():
    try:
        return main.send({"v": 1, "op": "status"}).get("ok") is True
    except main.BlockNotRunning:
        return False


@unittest.skipUnless(sys.platform == "win32" and block_running(), "Totality is not running")
class Live(unittest.TestCase):
    def test_real_pipe_search_is_fast(self):
        import time
        main.query("report")  # warm
        t = time.perf_counter()
        r = main.handle({"method": "query", "parameters": ["report"]})["result"]
        ms = (time.perf_counter() - t) * 1000
        print("live query: %d results in %.0f ms (in-process, includes the pipe round trip)" % (len(r), ms))
        self.assertTrue(r)
        self.assertLess(ms, 100)


if __name__ == "__main__":
    unittest.main(verbosity=2)
