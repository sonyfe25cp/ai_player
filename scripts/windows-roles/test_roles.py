"""Offline tests with no runtime download, real app-data changes or speaker output."""
import hashlib
import io
import json
from pathlib import Path
import tempfile
import threading
import unittest
from unittest.mock import patch
import uuid
import wave

import roles
from roles import assets, server


def wav(rate):
    result = io.BytesIO()
    with wave.open(result, "wb") as pcm:
        pcm.setparams((1, 2, rate, 0, "NONE", ""))
        pcm.writeframes(b"\x30\0\xd0\xff" * 6000)
    return result.getvalue()


class RoleTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name)
        self.path = self.home / "local-voices.json"

    def test_merge_preserves_names_entries_bom_backup_and_is_idempotent(self):
        roles.merge_manifest(self.path, "ganyu", True)
        rows = json.loads(self.path.read_bytes())
        rows[0]["name"] = "我改的名称"
        rows.append({**rows[0], "id": "custom", "port": 3011})
        old = json.dumps(rows).encode("utf-8-sig")
        self.path.write_bytes(old)
        roles.merge_manifest(self.path, "jingjing", True)
        self.assertEqual(json.loads(self.path.read_bytes())[:4], rows)
        self.assertEqual(len(json.loads(self.path.read_bytes())), 10)
        for role in roles.ROLES:
            roles.merge_manifest(self.path, role, True)
        self.assertEqual([p.read_bytes() for p in self.home.glob("*.bak")], [old])

    def test_manifest_conflicts_and_invalid_content_leave_original(self):
        roles.merge_manifest(self.path, "jingjing", True)
        row = json.loads(self.path.read_bytes())[0]
        for bad in [b"{", b"{}", b" " * 65537, b'[{"id":1,"id":2}]',
                    json.dumps([row, row]).encode(), json.dumps([{**row, "port": 9988}]).encode(),
                    json.dumps([{**row, "locale": "fake"}]).encode(),
                    json.dumps([{**row, "url": "localhost"}]).encode(),
                    json.dumps([{**row, "id": str(i)} for i in range(64)]).encode()]:
            self.path.write_bytes(bad)
            with self.assertRaises(ValueError):
                roles.merge_manifest(self.path, "jingjing", True)
            self.assertEqual(self.path.read_bytes(), bad)
        self.assertFalse(list(self.home.glob("*.bak")))

    def test_checked_resume_never_executes_bad_files(self):
        path = self.home / "asset"
        part = self.home / "asset.part"
        spec = (6, hashlib.sha256(b"abcdef").hexdigest())
        part.write_bytes(b"abc")
        with patch("urllib.request.build_opener") as opener:
            response = io.BytesIO(b"def")
            response.status, response.headers = 206, {"Content-Range": "bytes 3-5/6"}
            opener.return_value.open.return_value = response
            assets.fetch(path, "https://example.invalid/file", spec)
            args, _ = opener.return_value.open.call_args
            self.assertEqual(args[0].get_header("Range"), "bytes=3-")
            self.assertEqual(path.read_bytes(), b"abcdef")
            assets.fetch(path, "https://example.invalid/file", spec)
            opener.return_value.open.assert_called_once()
            path.unlink()
            part.write_bytes(b"badbad")
            with self.assertRaises(ValueError):
                assets.fetch(path, "https://example.invalid/file", spec)
            self.assertFalse(path.exists() or part.exists())
            with self.assertRaises(ValueError):
                assets.fetch(path, "http://example.invalid/file", spec)

    def test_presets_never_execute_python(self):
        code = b'raise RuntimeError()\nSTYLES = {"happy": 1}\nREFS = {"xie": ("a", "b")}\n'
        preset = self.home / "presets.txt"
        preset.write_bytes(code)
        with patch.object(assets, "PRESETS", (len(code), hashlib.sha256(code).hexdigest())):
            self.assertEqual(assets.read_presets(preset), ({"happy": 1}, "b"))

    def test_windows_cli_argument_boundaries_and_cleanup(self):
        presets = ({"shy": ("direction", 2.0, "害羞")}, "参考文本")
        with patch.object(assets, "verify"), patch.object(assets, "read_presets", return_value=presets):
            speak = roles.load_jingjing(self.home, "q4", "te-cpu")
        text = '说 "你好" & --cpu'
        outputs = []

        def render(args, **kwargs):
            self.assertFalse(kwargs.get("shell"))
            self.assertEqual(args[args.index("--text") + 1], text)
            self.assertEqual(args[args.index("--seed") + 1], "7")
            self.assertEqual(args[args.index("--instruction") + 1], "害羞")
            self.assertIn("--te-cpu", args)
            self.assertNotIn("--cpu", args)
            self.assertNotIn("--stdin", args)
            out = args[args.index("--output") + 1]
            outputs.append(out)
            out.write_bytes(wav(24000))

        with patch("subprocess.run", side_effect=render):
            server.validate(speak("shy", text))
        self.assertFalse(outputs[0].exists())

    def test_ganyu_handles_mixed_questions(self):
        spoken = roles.speakable("NPC 的 HP 剩 50.5%，坐标 3.8，打 Boss 🐳！")
        for part in ("任务人物", "生命值", "百分之50点5", "3点8", "首领"):
            self.assertIn(part, spoken)
        self.assertNotRegex(spoken, "[a-zA-Z%🐳]")
        self.assertNotRegex(roles.speakable("123456789012"), "[0-9]{10}")
        self.assertLessEqual(len(roles.speakable("W" * 80)), 80)

    def test_http_owned_service_only_and_all_voice_routes(self):
        for role, (model, _, styles, rate) in roles.ROLES.items():
            calls = []
            with roles.Service((server.HOST, 0), roles.Handler) as srv:
                port = srv.server_address[1]
                srv.model, srv.styles, srv.busy = model, styles, threading.Lock()
                srv.instance = uuid.uuid4().hex
                srv.speak = lambda style, text: calls.append(style) or wav(rate)
                th = threading.Thread(target=srv.serve_forever, daemon=True)
                th.start()
                try:
                    marker = self.home / "instance"
                    marker.write_text(uuid.uuid4().hex)
                    with patch.dict(roles.ROLES, {role: (model, port, styles, rate)}):
                        with self.assertRaises(RuntimeError):
                            roles.stop(self.home, role)
                        with self.assertRaises(RuntimeError):
                            roles.test_audio(self.home, role, False)
                        self.assertTrue(marker.exists())
                        self.assertEqual(calls, [])
                        marker.write_text(srv.instance)
                        roles.test_audio(self.home, role, True)
                        self.assertEqual(tuple(calls), styles)
                finally:
                    srv.shutdown()
                    th.join()


if __name__ == "__main__":
    unittest.main()
