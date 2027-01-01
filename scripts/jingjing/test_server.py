"""Offline contract and loopback tests, no model download or speech generation."""
import http.client
import io
import json
from pathlib import Path
import threading
import unittest
from unittest.mock import patch
import wave

import server


def sample():
    f = io.BytesIO()
    with wave.open(f, "wb") as wav:
        wav.setparams((1, 2, 24000, 0, "NONE", ""))
        wav.writeframes(b"\x30\x00\xd0\xff" * 6000)
    return f.getvalue()


def request(**changes):
    data = dict(model=server.MODEL, input="回来啦！", voice="jingjing-natural", response_format="wav")
    data.update(changes)
    return json.dumps(data).encode()


class VoiceTests(unittest.TestCase):
    def test_manifest(self):
        file = Path(__file__).resolve().parents[2] / "data/examples/jingjing-voices.json"
        configs = json.loads(file.read_text(encoding="utf-8"))
        self.assertEqual([c["id"] for c in configs], ["jingjing-" + k for k in server.STYLES])
        for c in configs:
            self.assertEqual((c["id"], c["locale"], c["port"]), (c["voice"], "zh-CN", server.PORT))
            self.assertEqual(server.decode(request(voice=c["voice"], model=c["model"]))[0],
                             c["id"].removeprefix("jingjing-"))

    def test_invalid_inputs(self):
        for change in [dict(model="other"), dict(voice="other"), dict(voice=[]), dict(input=1),
                       dict(input="。 "), dict(input="词" * 81), dict(input="x\x00"),
                       dict(input="x\ud800"), dict(response_format="mp3"), dict(unknown=None)]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                server.decode(request(**change))
        self.assertEqual(server.decode(request(input=" 你好\n再见 "))[1], "你好 再见")

    def test_wav(self):
        raw = sample()
        server.validate(raw)
        for invalid in [raw[:-2], raw[:44] + bytes(len(raw) - 44)]:
            with self.assertRaises(ValueError):
                server.validate(invalid)

    def test_http(self):
        with server.ThreadingHTTPServer((server.HOST, 0), server.Handler) as httpd:
            httpd.busy = threading.Lock()
            httpd.model, httpd.styles = server.MODEL, server.STYLES
            thread = threading.Thread(target=httpd.serve_forever, daemon=True)
            thread.start()
            try:
                def post(body=None, **headers):
                    conn = http.client.HTTPConnection(*httpd.server_address, timeout=2)
                    try:
                        conn.request("POST", "/v1/audio/speech", body or request(),
                                     {"Content-Type": "application/json", **headers})
                        resp = conn.getresponse()
                        return resp.status, resp.read()
                    finally:
                        conn.close()

                with patch.object(server, "synthesize", return_value=sample()) as speak:
                    httpd.speak = speak
                    self.assertEqual(post(Origin="https://example.com")[0], 403)
                    self.assertEqual(post(Host="example.org")[0], 403)
                    self.assertEqual(post(**{"Content-Type": "text/plain"})[0], 415)
                    self.assertEqual(post(b"[" * 8150)[0], 400)
                    self.assertEqual(post(b"x" * 8193)[0], 413)
                    with httpd.busy:
                        self.assertEqual(post()[0], 429)
                    speak.assert_not_called()
                    self.assertEqual(post(), (200, sample()))
                    speak.assert_called_once_with("natural", "回来啦！")
            finally:
                httpd.shutdown()
                thread.join()


if __name__ == "__main__":
    unittest.main()
