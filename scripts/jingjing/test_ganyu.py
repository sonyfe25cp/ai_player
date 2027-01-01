"""No inference runtime required."""
import json
from pathlib import Path
import unittest

import ganyu
import server


class GanyuTests(unittest.TestCase):
    def test_voice_routing(self):
        path = Path(__file__).resolve().parents[2] / "data/examples/ganyu-voices.json"
        rows = json.loads(path.read_text(encoding="utf-8"))
        self.assertEqual([c["id"] for c in rows], ["ganyu-" + k for k in ganyu.SPEEDS])
        for item in rows:
            self.assertEqual(item["port"], ganyu.PORT)
            msg = dict(input="回城", response_format="wav", model=item["model"], voice=item["voice"])
            body = json.dumps(msg).encode()
            style, _ = server.decode(body, ganyu.MODEL, ganyu.SPEEDS)
            self.assertEqual(item["id"], "ganyu-" + style)
            with self.assertRaises(ValueError):
                server.decode(body)

    def test_chinese(self):
        chars = set("个还差两")
        self.assertEqual(ganyu.prepare("还差２个。", chars), "还差两个。")
        self.assertEqual(ganyu.prepare("还差12个。", chars), "还差12个。")
        for bad in ["ABC", "000000000000000", "🌙"]:
            with self.assertRaises(server.InvalidText):
                ganyu.prepare(bad, chars)
