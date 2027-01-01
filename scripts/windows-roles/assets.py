"""Only installation can fetch data. No network discovery or remote Python imports."""
import ast
import hashlib
import http.client
from importlib import metadata
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request
import zipfile

GANYU_URL = ("https://huggingface.co/csukuangfj/vits-hf-zh-jp-zomehwh/resolve/"
             "ffea407f2a358bbc86e0b88a077202801d1f99d9/")
BREEZE_URL = ("https://huggingface.co/HoppouAI/Breeze-TTS-2.cpp/resolve/"
              "e4fae6493ffb8bbeacc402d1b36f18dfa18fc8d5/")
VOICE_URL = ("https://raw.githubusercontent.com/mynya/jingjing-voice/"
             "4131495f9d3e47cd252b3da6472f94529703d761/")
GANYU = {
    "config.json": (22375, "0709db7ac44072041c3db8c810ef863a3d20a3dd11f2aeffbfe79e4d9eeee187"),
    "lexicon.txt": (781852, "aa22a421a2caaf32809bba165fb38814199b96ab48ad55f6696db6dc22a1fecf"),
    "number.fst": (64482, "743f402181fcfebf76cc2f0546b71fa26476e626fbe4e460fb7b4c3a7a8bd5bd"),
    "tokens.txt": (268, "ca85bcef54e1cb549875df82f2e9f23259abf1c52a34e79c2bccba2511ef47d1"),
    "vits-hf-zh-jp-zomehwh.onnx": (121899993, "227f68cec4ee79e80845b2f7bbb9f9f654b95cab1d69be54e78af46c33e07935"),
}
GGUF = {
    "q4": ("breeze-tts-2-q4_k.gguf", 2538909376, "483418fbbb438f5f1c08dbe2b017e42db0f1d126765cd3f772d8622a30a4915c"),
    "q8": ("breeze-tts-2-q8_0.gguf", 3568844480, "a02bcc4b69b0601032727f8040c4942149b1b73aa0f69022fe5aaa6a8f0ef879"),
}
PRESETS = (7660, "f494382d463f4c2261ad7670efbd97ca8d2cb1ec5c852c25ac34313171c2a351")
REFERENCE = (900018, "8e6eafe1cfd60c9d4e881a9f86257567ade86b258ed65a5601aac3e23b8f9ec1")
RUNTIME = "breeze-tts-2-v0.1.7-windows-x64-vulkan"
ARCHIVE = (72930161, "63fb117e5c6b04e33ac513d6ca80c621d01bdbdebcf7a8486f872d181ae3c88f")
CLI = (59535730, "482018a9b5b044ddbd46faa89222a0f8f962b4d0666cd6d59b82fad583abab50")


def verify(path, spec):
    size, expected = spec
    if not path.is_file() or path.is_symlink() or path.stat().st_size != size:
        raise ValueError(f"文件缺失、为链接或大小不符，请重新安装。{path}")
    digest = hashlib.sha256()
    with path.open("rb") as src:
        for block in iter(lambda: src.read(4 << 20), b""):
            digest.update(block)
    if digest.hexdigest() != expected:
        raise ValueError(f"SHA-256 校验失败，未执行文件。请先移走损坏的文件再重装。{path}")


class HTTPSOnly(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if not newurl.startswith("https://"):
            raise ValueError("拒绝非 HTTPS 重定向")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def fetch(path, url, spec):
    """Resume large files across installer runs. Publish only checked files."""
    if path.exists():
        verify(path, spec)
        return
    size = spec[0]
    path.parent.mkdir(parents=True, exist_ok=True)
    part = path.with_name(path.name + ".part")
    if not url.startswith("https://") or path.is_symlink() or part.is_symlink():
        raise ValueError("下载地址或保存路径不安全")
    opener = urllib.request.build_opener(HTTPSOnly())
    print(f"下载并校验 {path.name}（{size / 1e6:.1f} MB）", flush=True)
    for attempt in range(3):
        offset = part.stat().st_size if part.exists() else 0
        if shutil.disk_usage(path.parent).free < size - offset + (128 << 20):
            raise OSError("安装盘空间不足。")
        try:
            if offset < size:
                headers = {"Range": f"bytes={offset}-"} if offset else {}
                with opener.open(urllib.request.Request(url, headers=headers), timeout=90) as response:
                    if response.status == 200:
                        offset = 0
                    elif response.status != 206 or response.headers.get("Content-Range") != f"bytes {offset}-{size - 1}/{size}":
                        raise OSError("服务器返回的文件范围错误")
                    with part.open("ab" if offset else "wb") as out:
                        mark = offset
                        while True:
                            block = response.read(1 << 20)
                            if not block:
                                break
                            offset += len(block)
                            if offset > size:
                                raise ValueError(f"{path.name} 超过预期大小")
                            out.write(block)
                            if offset - mark >= 64 << 20:
                                print(f"{path.name}  {100 * offset // size}%", flush=True)
                                mark = offset
                    if offset < size:
                        raise OSError("下载中断")
            verify(part, spec)
            part.replace(path)
            return
        except ValueError:
            part.unlink(missing_ok=True)
            raise
        except (OSError, http.client.HTTPException):
            if attempt == 2:
                raise OSError(f"{path.name} 下载失败。请检查网络并重试，支持断点续传。") from None
            time.sleep(1 + attempt)


def install_ganyu(home):
    packages = {"sherpa-onnx": "2.0.4", "sherpa-onnx-core": "2.0.4", "numpy": "2.6.0"}
    try:
        installed = all(metadata.version(k) == v for k, v in packages.items())
    except metadata.PackageNotFoundError:
        installed = False
    if not installed:
        lock = Path(__file__).with_name("requirements.txt")
        subprocess.run([sys.executable, "-I", "-m", "pip", "--isolated", "--disable-pip-version-check",
                        "install", "--no-index", "--no-deps", "--only-binary=:all:", "--require-hashes",
                        "-r", lock], env={**os.environ, "PIP_CONFIG_FILE": os.devnull}, check=True)
    for name, spec in GANYU.items():
        fetch(home / "models" / name, GANYU_URL + name, spec)


def install_jingjing(home, variant):
    cli = home / "breeze-cli.exe"
    if not cli.exists():
        archive = home / (RUNTIME + ".zip")
        url = "https://github.com/HoppouAI/Breeze-TTS-2.cpp/releases/download/v0.1.7/"
        fetch(archive, url + archive.name, ARCHIVE)
        with tempfile.TemporaryDirectory(dir=home) as temp, zipfile.ZipFile(archive) as z:
            target = Path(temp) / cli.name
            with z.open(RUNTIME + "/" + cli.name) as src, target.open("xb") as out:
                shutil.copyfileobj(src, out)
            verify(target, CLI)
            target.replace(cli)
    verify(cli, CLI)
    fetch(home / "presets.txt", VOICE_URL + "breeze.py", PRESETS)
    fetch(home / "xie.wav", VOICE_URL + "refs/ref_jing_xie_10s.wav", REFERENCE)
    name, *spec = GGUF[variant]
    fetch(home / name, BREEZE_URL + name, spec)


def read_presets(path):
    # Interpret only the author's literal dictionaries. Never import or execute downloaded code.
    verify(path, PRESETS)
    params = {}
    for item in ast.parse(path.read_bytes()).body:
        if isinstance(item, ast.Assign) and isinstance(item.targets[0], ast.Name):
            key = item.targets[0].id
            if key in ("STYLES", "REFS"):
                params[key] = ast.literal_eval(item.value)
    return params["STYLES"], params["REFS"]["xie"][1]
