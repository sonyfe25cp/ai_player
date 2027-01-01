"""溪灯 Windows 本地角色安装、启动、停止和合成自检。"""
import argparse
import http.client
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unicodedata
import uuid
import wave

HERE = Path(__file__).resolve().parent
DATA = HERE.parents[1] / "data"
sys.path[:0] = [str(HERE), str(HERE.parent / "jingjing")]

import assets
import ganyu
import server

ROLES = {"ganyu": (ganyu.MODEL, ganyu.PORT, tuple(ganyu.SPEEDS), ganyu.RATE),
         "jingjing": (server.MODEL, server.PORT, server.STYLES, 24000)}
NAMES = {"ganyu": "甘雨", "jingjing": "鲸鱼娘"}
DEVICES = {"auto": [], "cpu": ["--cpu"], "te-cpu": ["--te-cpu"]}
HIDDEN = getattr(subprocess, "CREATE_NO_WINDOW", 0)


def unique_fields(items):
    fields = dict(items)
    if len(items) != len(fields):
        raise ValueError("清单包含重复字段，未覆盖。")
    return fields


def read_manifest(path):
    if path.is_symlink():
        raise ValueError("拒绝覆盖链接形式的清单。")
    if not path.exists():
        return None
    with path.open("rb") as f:
        data = f.read(65537)
    if len(data) > 65536:
        raise ValueError("清单超过 64 KiB。")
    return data


def merge_manifest(path, role, save=False):
    """Match src/local_voice.rs. Validate before downloading, back up before publishing."""
    old = read_manifest(path)
    rows = [] if old is None else json.loads(old.decode("utf-8-sig"), object_pairs_hook=unique_fields)
    if not isinstance(rows, list):
        raise ValueError("已有 local-voices.json 不是列表，未覆盖。")
    source = DATA / "examples" / (role + "-voices.json")
    desired = json.loads(source.read_text("utf-8"), object_pairs_hook=unique_fields)
    model, port, styles, _ = ROLES[role]
    if [(r["id"], r["voice"], r["model"], r["port"], r["locale"]) for r in desired] != [
            (role + "-" + s, role + "-" + s, model, port, "zh-CN") for s in styles]:
        raise ValueError("随包清单与服务不匹配。")
    locales = {v["locale"] for v in json.loads((DATA / "voice-packs.json").read_text("utf-8"))}
    def token(s):
        return s[:1].isalnum() and all(c.isalnum() or c in "._-" for c in s)

    for entry in rows + desired:
        if (not isinstance(entry, dict) or set(entry) != {"id", "name", "locale", "port", "model", "voice"}
                or type(entry["port"]) is not int or not 1024 <= entry["port"] <= 65535
                or not all(isinstance(v, str) for k, v in entry.items() if k != "port")):
            raise ValueError("本地角色清单字段错误，未覆盖。")
        ident, name = entry["id"], entry["name"]
        if not (ident.isascii() and token(ident) and len(ident) <= 48 and entry["locale"] in locales
                and name == name.strip() and len(name) <= 40 and any(c.isalnum() for c in name)
                and all(c.isalnum() or c in " ._-·（）()" for c in name)
                and len(entry["model"].encode()) <= 96 and all(map(token, entry["model"].split("/")))
                and len(entry["voice"].encode()) <= 96 and token(entry["voice"])):
            raise ValueError("角色配置不符合溪灯要求，未覆盖。")
    by_id = {v["id"]: v for v in rows}
    if len(by_id) != len(rows):
        raise ValueError("原有清单含重复 ID，未覆盖。")
    before = len(rows)
    for item in desired:
        prev = by_id.get(item["id"])
        if prev is None:
            rows.append(item)
        elif prev != {**item, "name": prev["name"]}:
            raise ValueError(f"角色 {item['id']} 与已有配置冲突，未覆盖。")
    if len(rows) == before:
        return
    merged = (json.dumps(rows, ensure_ascii=False, indent=2) + "\n").encode()
    if len(rows) > 64 or len(merged) > 65536:
        raise ValueError("合并会超出 64 个音色或 64 KiB，未覆盖。")
    if not save:
        return
    if old is not None:
        backup = path.with_suffix("." + uuid.uuid4().hex + ".bak")
        with backup.open("xb") as out:
            out.write(old)
        print(f"原清单已备份到 {backup}")
    with tempfile.TemporaryDirectory(dir=path.parent) as stage:
        tmp = Path(stage) / path.name
        tmp.write_bytes(merged)
        if read_manifest(path) != old:
            raise ValueError("清单已被其他程序修改，未覆盖。请重试。")
        tmp.replace(path)


# Chinese-only lexicon. Keep the on-screen answer intact, adapt only its spoken form.
TERMS = {"WOW": "魔兽世界", "NPC": "任务人物", "DPS": "输出", "AOE": "范围伤害",
         "HP": "生命值", "MP": "法力值", "XP": "经验值", "CD": "冷却时间",
         "BUFF": "增益", "DEBUFF": "减益", "PVP": "玩家对战", "PVE": "副本战斗",
         "BOSS": "首领", "TANK": "坦克", "LV": "等级", "AFK": "暂离"}
LETTERS = "诶 比 西 迪 伊 艾弗 吉 艾尺 艾 杰 开 艾勒 艾姆 恩 欧 皮 丘 阿尔 艾丝 提 优 维 达不溜 艾克斯 歪 贼德".split()


def speakable(text):
    def word(match):
        s = match[0].upper()
        return TERMS.get(s) or "".join(LETTERS[ord(c) - 65] for c in s)

    text = unicodedata.normalize("NFKC", text)
    text = re.sub(r"([0-9]+(?:\.[0-9]+)?)\s*%", r"百分之\1", text)
    text = re.sub(r"(?<=\d)\.(?=\d)", "点", text)
    text = re.sub(r"(?<=\d)/(?=\d)", "比", text)
    text = re.sub("[0-9]{10,}", lambda m: "".join("零一二三四五六七八九"[int(d)] for d in m[0]), text)
    text = re.sub("[a-zA-Z]+", word, text)
    text = re.sub(r"[^一-龥0-9，,.!?。]+", "，", text).strip("，")
    return text[:server.MAX_INPUT]


def load_ganyu(home):
    for name, spec in assets.GANYU.items():
        assets.verify(home / "models" / name, spec)
    # Use an ASCII relative path in the Windows native engine, even for Chinese user names.
    speak = ganyu.load(Path("models") if home == Path.cwd() else home / "models")
    return lambda style, text: speak(style, speakable(text))


def load_jingjing(home, variant, device):
    name, *spec = assets.GGUF[variant]
    cli = home / "breeze-cli.exe"
    assets.verify(cli, assets.CLI)
    assets.verify(home / name, spec)
    assets.verify(home / "xie.wav", assets.REFERENCE)
    styles, ref_text = assets.read_presets(home / "presets.txt")

    def speak(style, text):
        _, cfg, instruction = styles[style]
        seed = {"shy": 7, "tease": 24, "sad": 9}.get(style, 42)
        with tempfile.TemporaryDirectory(dir=home) as temp:
            out = Path(temp) / "speech.wav"
            # Upstream Windows CLI accepts UTF-8 argv, not the local Mac-only stdin patch.
            args = [cli, home / name, "--text", text, "--ref-audio", home / "xie.wav",
                    "--ref-text", ref_text, "--cfg-scale", str(cfg), "--seed", str(seed),
                    "--output", out, *DEVICES[device]]
            if instruction:
                args += ["--instruction", instruction]
            subprocess.run(args, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL, timeout=42, check=True, cwd=home,
                           creationflags=HIDDEN)
            raw = out.read_bytes()
            server.validate(raw)
            return raw

    return speak


class Handler(server.Handler):
    def end_headers(self):
        self.send_header("X-Xideng-Instance", self.server.instance)
        super().end_headers()


class Service(server.ThreadingHTTPServer):
    allow_reuse_address = False
    daemon_threads = False

    def server_bind(self):
        if hasattr(socket, "SO_EXCLUSIVEADDRUSE"):
            self.socket.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        super().server_bind()


def serve(home, role, instance):
    os.chdir(home)
    model, port, styles, _ = ROLES[role]
    marker = home / "instance"
    with Service((server.HOST, port), Handler, bind_and_activate=False) as httpd:
        httpd.server_bind()
        httpd.model, httpd.styles = model, styles
        httpd.page = "溪灯本地语音已就绪，请在溪灯中试听。".encode()
        httpd.instance, httpd.busy, httpd.timeout = instance, threading.Lock(), .25
        if role == "ganyu":
            httpd.speak = load_ganyu(home)
        else:
            settings = json.loads((home / "settings.json").read_text("utf-8"))
            httpd.speak = load_jingjing(home, settings["variant"], settings["device"])
        httpd.server_activate()
        while marker.exists() and marker.read_text("ascii") == instance:
            httpd.handle_request()


def active(home, role):
    model, port, _, _ = ROLES[role]
    # A closed Winsock port can take multiple SYN attempts to report refusal.
    conn = http.client.HTTPConnection(server.HOST, port, timeout=4)
    try:
        conn.request("GET", "/health")
        resp = conn.getresponse()
        marker = home / "instance"
        if (resp.status == 200 and marker.is_file() and not marker.is_symlink()
                and re.fullmatch("[0-9a-f]{32}", resp.getheader("X-Xideng-Instance", ""))
                and resp.getheader("X-Xideng-Instance") == marker.read_text("ascii")
                and json.loads(resp.read(2048))["model"] == model):
            return True
    except ConnectionRefusedError:
        return False
    except (OSError, ValueError, KeyError, TypeError, http.client.HTTPException):
        pass
    finally:
        conn.close()
    raise RuntimeError(f"端口 {port} 已被其他服务占用或服务无响应，未发送台词也未停止进程。")


def start(home, role):
    if active(home, role):
        return
    marker = home / "instance"
    instance = uuid.uuid4().hex
    marker.unlink(missing_ok=True)
    marker.write_text(instance, "ascii")
    child = subprocess.Popen([sys.executable, "-I", "-B", "-X", "utf8", Path(__file__).resolve(),
                              "serve", role, "--instance", instance], cwd=home, creationflags=HIDDEN,
                             stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        print(f"正在校验并启动{NAMES[role]}，首次启动可能需要一些时间…", flush=True)
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline and child.poll() is None:
            time.sleep(.3)
            try:
                if active(home, role):
                    return
            except RuntimeError:
                continue  # GPU/model validation may still be in progress.
        raise RuntimeError(f"{NAMES[role]}启动失败，请检查模型、端口、运行库，或重新安装。")
    except BaseException:
        marker.unlink(missing_ok=True)
        raise


def stop(home, role):
    if active(home, role):
        (home / "instance").unlink()
        # An active render may still be finishing. Never kill processes by PID or port.
        for _ in range(90):
            time.sleep(.5)
            with socket.socket() as sock:
                sock.settimeout(.4)
                if sock.connect_ex((server.HOST, ROLES[role][1])) != 0:
                    return
        raise RuntimeError("服务正在结束合成，请稍后再试。")


def test_audio(home, role, all_styles):
    model, port, styles, rate = ROLES[role]
    for style in styles if all_styles else styles[:1]:
        if not active(home, role):
            raise RuntimeError(f"请先启动{NAMES[role]}。")
        voice = role + "-" + style
        body = json.dumps(dict(model=model, input="你好，准备出发。", voice=voice, response_format="wav"))
        conn = http.client.HTTPConnection(server.HOST, port, timeout=45)
        try:
            conn.request("POST", "/v1/audio/speech", body, {"Content-Type": "application/json"})
            resp = conn.getresponse()
            if resp.status != 200:
                raise RuntimeError(f"{voice} 合成失败 HTTP {resp.status}，请检查显存、驱动或改用短句。")
            server.validate(resp.read((16 << 20) + 1), rate)
            print(f"{voice} 通过，{rate} Hz 单声道 WAV。")
        finally:
            conn.close()


def manage(root, role, args):
    home = root / "roles-v1" / role
    manifest = root / "local-voices.json"
    for target in (home, home / "models", home / "settings.json", home / "models" / "zh.txt"):
        if target.is_symlink() or (hasattr(target, "is_junction") and target.is_junction()):
            raise ValueError(f"角色目录或文件为链接，已停止操作。{target}")
    if args.action == "serve":
        serve(home, role, args.instance)
        return
    if args.action == "stop":
        stop(home, role)
        print(f"{NAMES[role]}已停止。")
        return
    if args.action == "test":
        test_audio(home, role, True)
        return
    install = args.action == "install"
    ready = home / ".ready"
    if install:
        merge_manifest(manifest, role)
        home.mkdir(parents=True, exist_ok=True)
        if role == "ganyu":
            assets.install_ganyu(home)
        else:
            assets.install_jingjing(home, args.variant)
        stop(home, role)
        if role == "jingjing":
            (home / "settings.json").write_text(
                json.dumps(dict(variant=args.variant, device=args.device)), encoding="utf-8")
    elif not ready.is_file():
        raise RuntimeError(f"请先安装{NAMES[role]}。")
    start(home, role)
    if install:
        try:
            test_audio(home, role, False)
            merge_manifest(manifest, role, save=True)
            ready.touch()
        except BaseException:
            stop(home, role)
            if role == "jingjing" and args.device != "cpu":
                print(f"若显卡驱动不兼容，可尝试 roles.cmd install jingjing --variant {args.variant} --cpu")
            raise
    print(f"{NAMES[role]}已就绪，127.0.0.1:{ROLES[role][1]}。")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    install = sub.add_parser("install")
    install.add_argument("role", choices=[*ROLES, "both"])
    install.add_argument("--variant", choices=assets.GGUF, default="q4")
    device = install.add_mutually_exclusive_group()
    for key in ("cpu", "te-cpu"):
        device.add_argument("--" + key, dest="device", action="store_const", const=key, default="auto")
    for key in ("start", "stop", "test"):
        sub.add_parser(key).add_argument("role", nargs="?", choices=[*ROLES, "both"], default="installed")
    child = sub.add_parser("serve")
    child.add_argument("role", choices=ROLES)
    child.add_argument("--instance", required=True)
    args = parser.parse_args()
    if os.name != "nt" or not os.environ.get("LOCALAPPDATA") or sys.prefix == sys.base_prefix:
        parser.error("请在 Windows 中运行 roles.cmd。")
    root = Path(os.environ["LOCALAPPDATA"]) / "Xideng"
    roles = list(ROLES) if args.role in ("both", "installed") else [args.role]
    if args.role == "installed":
        roles = [r for r in roles if (root / "roles-v1" / r / ".ready").is_file()]
    if not roles:
        parser.error("尚未安装任何角色。")
    success = True
    for role in roles:
        try:
            manage(root, role, args)
        except subprocess.SubprocessError:
            print(f"{NAMES[role]}依赖安装失败，请检查网络、磁盘和运行库。")
            success = False
        except (ValueError, KeyError, OSError, RuntimeError, wave.Error, http.client.HTTPException) as exc:
            print(f"{NAMES[role]}操作失败。{exc}")
            success = False
    if args.action in ("install", "start"):
        print("请在溪灯的语音播报设置中选本地角色，重新读取清单，核对端口并勾选本次允许。")
    return 0 if success else 1


if __name__ == "__main__":
    sys.exit(main())
