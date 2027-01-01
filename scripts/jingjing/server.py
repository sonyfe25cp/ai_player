"""Personal Jingjing audition on this Mac. Run via manage.py, on loopback only."""
import argparse
import io
import json
import subprocess
import sys
import tempfile
import threading
import wave
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

HOST, PORT = "127.0.0.1", 18888
MODEL = "jingjing-breeze"
STYLES = ("natural", "tease", "happy", "shy", "cling", "sad")
HOME = Path.home() / "Models" / "Xideng-Jingjing"
SOURCE = HOME / "voice"
CLI = HOME / "cpp/build/breeze-cli"
GGUF = HOME / "models/q8/breeze-tts-2-q8_0.gguf"
MAX_INPUT = 80


def decode(body, model=MODEL, styles=STYLES):
    data = json.loads(body.decode("utf-8"))
    if not isinstance(data, dict) or set(data) != {"model", "input", "voice", "response_format"}:
        raise ValueError("请求字段有误")
    if data["model"] != model or data["response_format"] != "wav":
        raise ValueError("请检查模型名和 WAV 输出设置")
    prefix = model.split("-", 1)[0] + "-"
    if data["voice"] not in [prefix + style for style in styles]:
        raise ValueError("未知的情绪")
    text = data["input"]
    if not isinstance(text, str) or len(text) > MAX_INPUT or not any(c.isalnum() for c in text):
        raise ValueError(f"请输入 1 到 {MAX_INPUT} 字的台词")
    text = " ".join(text.split())
    if not text.isprintable():
        raise ValueError("台词包含无法朗读的字符")
    return data["voice"].removeprefix(prefix), text


def validate(raw, expected_rate=24000):
    with wave.open(io.BytesIO(raw)) as wav:
        count = wav.getnframes()
        rate = wav.getframerate()
        if (wav.getnchannels(), wav.getsampwidth(), rate) != (1, 2, expected_rate):
            raise ValueError("采样格式有误")
        if not rate // 5 < count <= rate * 120:
            raise ValueError("时长有误")
        frames = wav.readframes(count)
        if len(frames) != 2 * count or not any(frames):
            raise ValueError("无有效音频")


def synthesize(style, text):
    # Load the upstream character's exact prompts. Only the CLI ever receives text.
    import breeze

    _, cfg, instruction = breeze.STYLES[style]
    ref, seed = "xie", {"shy": 7, "tease": 24, "sad": 9}.get(style, 42)
    with tempfile.TemporaryDirectory(prefix="xideng-jingjing-") as folder:
        output = Path(folder) / "speech.wav"
        args = [CLI, GGUF, "--stdin", "--voice", ref, "--voices-dir", HOME / "voices",
                "--cfg-scale", str(cfg), "--seed", str(seed), "--output", output]
        if instruction:
            args.extend(["--instruction", instruction])
        subprocess.run(args, input=text.encode("utf8"), timeout=42, check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        raw = output.read_bytes()
        validate(raw)
        return raw


class InvalidText(ValueError):
    pass


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass  # Never log request content or paths.

    def setup(self):
        super().setup()
        self.connection.settimeout(5)

    def send_data(self, code, mime, body):
        self.send_response(code)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("X-Frame-Options", "DENY")
        self.send_header("Cross-Origin-Resource-Policy", "same-origin")
        self.end_headers()
        self.wfile.write(body)

    def error(self, code, msg):
        self.send_data(code, "application/json", json.dumps({"error": msg}).encode())

    def allowed(self):
        host = "%s:%d" % self.server.server_address
        if self.headers.get_all("Host") != [host]:
            return False
        origins = self.headers.get_all("Origin")
        return origins is None or origins == ["http://" + host]

    def do_GET(self):
        if not self.allowed():
            self.error(403, "仅允许本机访问")
        elif self.path == "/":
            self.send_data(200, "text/html; charset=utf-8", self.server.page)
        elif self.path == "/health":
            self.send_data(200, "application/json", json.dumps({
                "model": self.server.model, "styles": self.server.styles, "busy": self.server.busy.locked()
            }).encode())
        elif self.path == "/favicon.ico":
            self.send_data(204, "image/x-icon", b"")
        else:
            self.error(404, "未知路径")

    def do_POST(self):
        if not self.allowed():
            return self.error(403, "仅允许本机访问")
        if self.path != "/v1/audio/speech":
            return self.error(404, "未知路径")
        if self.headers.get_content_type() != "application/json":
            return self.error(415, "需要 JSON 请求")
        try:
            if "Transfer-Encoding" in self.headers or len(self.headers.get_all("Content-Length", [])) != 1:
                raise ValueError
            n = int(self.headers["Content-Length"])
            if not 0 < n <= 8192:
                return self.error(413, "请求过大或为空")
            body = self.rfile.read(n)
            if len(body) != n:
                raise ValueError
            style, text = decode(body, self.server.model, self.server.styles)
        except (ValueError, RecursionError, OSError):
            return self.error(400, "请检查音色与台词，最多 80 字")
        if not self.server.busy.acquire(blocking=False):
            return self.error(429, "上一句还在合成，请稍后重试")
        try:
            raw = self.server.speak(style, text)
        except InvalidText as exc:
            return self.error(400, str(exc))
        except subprocess.TimeoutExpired:
            return self.error(504, "合成超时，请把台词分成短句")
        except (subprocess.SubprocessError, OSError, ValueError, RuntimeError, wave.Error, EOFError):
            return self.error(500, "本机合成失败，请检查模型和参考音")
        finally:
            self.server.busy.release()
        self.send_data(200, "audio/wav", raw)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("preview", type=Path)
    page = parser.parse_args().preview.read_bytes()
    sys.path.insert(0, str(SOURCE))
    import breeze

    if not set(STYLES).issubset(breeze.STYLES):
        raise SystemExit("声音预设缺失")
    for file in (GGUF, CLI, HOME / "voices/xie.breeze"):
        if not file.is_file():
            raise SystemExit(f"缺少文件 {file}")
    serve(page, PORT, MODEL, STYLES, synthesize)


def serve(page, port, model, styles, speak):
    with ThreadingHTTPServer((HOST, port), Handler) as server:
        server.model = model
        server.styles = tuple(styles)
        server.speak = speak
        server.page = page
        server.busy = threading.Lock()
        server.serve_forever()


if __name__ == "__main__":
    main()
