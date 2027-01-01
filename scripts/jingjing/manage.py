"""Start or stop the per-login local audition. No automatic login item."""
import argparse
import http.client
import json
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import time

from server import HOST

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--ganyu", action="store_true", help="管理甘雨服务")
actions = parser.add_subparsers(dest="action", required=True)
actions.add_parser("stop")
run = actions.add_parser("start")
run.add_argument("preview", type=Path)
run.add_argument("--open", action="store_true")
options = parser.parse_args()
if options.ganyu:
    from ganyu import HOME, MODEL, PORT
    NAME, SCRIPT = "甘雨", "ganyu.py"
else:
    from server import HOME, MODEL, PORT
    NAME, SCRIPT = "鲸鱼娘", "server.py"

LABEL = "local.xideng." + MODEL.split("-")[0]
DOMAIN = f"gui/{os.getuid()}"
UNIT = f"{DOMAIN}/{LABEL}"
APP = HOME / "service"
PLIST = APP / f"{LABEL}.plist"
URL = f"http://{HOST}:{PORT}/"


def loaded():
    return subprocess.run(["/bin/launchctl", "print", UNIT], stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL).returncode == 0


def healthy():
    conn = http.client.HTTPConnection(HOST, PORT, timeout=1)
    try:
        conn.request("GET", "/health")
        response = conn.getresponse()
        return response.status == 200 and json.loads(response.read(2048)).get("model") == MODEL
    except (OSError, ValueError, AttributeError, http.client.HTTPException):
        return False
    finally:
        conn.close()


def stop():
    if loaded():
        subprocess.run(["/bin/launchctl", "bootout", UNIT], check=True)
        for _ in range(50):
            if not loaded():
                break
            time.sleep(.1)
    print(f"已停止{NAME}本机服务。离线试听仍可使用。")


def start(preview):
    if loaded() and not healthy():
        stop()
    if not loaded():
        APP.mkdir(exist_ok=True, mode=0o700)
        # launchd doesn't need access to the user's Documents folder.
        for src, name in [(Path(__file__).with_name("server.py"), "server.py"),
                          (preview, "preview.html")]:
            shutil.copyfile(src, APP / name)
        if options.ganyu:
            shutil.copyfile(Path(__file__).with_name(SCRIPT), APP / SCRIPT)
        PLIST.write_bytes(plistlib.dumps({
            "Label": LABEL,
            "ProgramArguments": [str(HOME / ".venv/bin/python"), "-EsB", str(APP / SCRIPT),
                                 str(APP / "preview.html")],
            "RunAtLoad": True, "WorkingDirectory": str(HOME), "ProcessType": "Interactive",
            "StandardErrorPath": str(HOME / "logs/server.log")
        }))
        subprocess.run(["/bin/launchctl", "bootstrap", DOMAIN, PLIST], check=True)
    for _ in range(70):
        if loaded() and healthy():
            print(f"{NAME}已就绪  {URL}")
            return
        time.sleep(.1)
    raise SystemExit(f"未能启动，请检查端口 {PORT} 及 {HOME / 'logs/server.log'}")


if __name__ == "__main__":
    if options.action == "stop":
        stop()
    else:
        start(options.preview)
        if options.open:
            subprocess.run(["/usr/bin/open", URL], check=True)
