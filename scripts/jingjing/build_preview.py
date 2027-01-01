"""Build the self-contained Jingjing audition page from six mono PCM16 WAVs."""

import argparse
import base64
import io
import json
import sys
import wave
from array import array
from pathlib import Path

STYLES = (
    ("natural", "自然"),
    ("tease", "调侃"),
    ("happy", "开心"),
    ("shy", "害羞"),
    ("cling", "撒娇"),
    ("sad", "委屈"),
)


def clip(path, key, label, note):
    raw = path.read_bytes()
    with wave.open(io.BytesIO(raw)) as wav:
        if (wav.getnchannels(), wav.getsampwidth(), wav.getcomptype()) != (1, 2, "NONE"):
            raise ValueError(f"{path} 需要单声道 16 位 PCM WAV")
        rate, frames = wav.getframerate(), wav.getnframes()
        samples = array("h", wav.readframes(frames))
    if sys.byteorder == "big":
        samples.byteswap()
    if len(samples) != frames or frames < 96 or not rate:
        raise ValueError(f"{path} 音频不完整")
    bins = 96
    peaks = [
        max(map(abs, samples[i * frames // bins:(i + 1) * frames // bins]))
        for i in range(bins)
    ]
    top = max(peaks)
    if top == 0:
        raise ValueError(f"{path} 是静音")
    return {
        "id": key, "name": label, "note": note,
        "duration": round(frames / rate, 4),
        "wave": [max(2, round(36 * (p / top) ** 0.65)) for p in peaks],
        "url": "data:audio/wav;base64," + base64.b64encode(raw).decode("ascii"),
    }


def build(folder, output):
    meta = json.loads((folder / "meta.json").read_text(encoding="utf-8-sig"))
    notes = meta.get("notes", {})
    if not isinstance(meta["text"], str) or not meta["text"].strip() or not isinstance(notes, dict):
        raise ValueError("meta.json 需要 text 字符串和 notes 对象")
    clips = [
        clip(folder / f"{key}.wav", key, label, str(notes.get(key, "")))
        for key, label in STYLES
    ]
    data = json.dumps({"text": meta["text"], "clips": clips}, ensure_ascii=False, separators=(",", ":"))
    template = Path(__file__).with_name("audition.html").read_text(encoding="utf-8")
    marker = "__JINGJING_CLIPS__"
    if template.count(marker) != 1:
        raise ValueError("试听页模板缺少唯一的数据插槽")
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(template.replace(marker, data.replace("<", r"\u003c")), encoding="utf-8")
    print(f"{output} · {len(clips)} 条 · {sum(c['duration'] for c in clips):.1f} 秒")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("audio_dir", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    build(args.audio_dir, args.output)
