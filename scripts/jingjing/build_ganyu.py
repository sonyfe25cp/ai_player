"""Build a self-contained page comparing three speaking rates for Ganyu VITS."""

import argparse
import json
import wave
from pathlib import Path

from build_preview import clip

RATES = (("normal", "自然"), ("slow", "舒缓"), ("fast", "轻快"))


def build(folder, output):
    meta = json.loads((folder / "meta.json").read_text(encoding="utf-8-sig"))
    text, notes = meta.get("text"), meta.get("notes", {})
    if not isinstance(text, str) or not text.strip() or not isinstance(notes, dict):
        raise ValueError("meta.json 需要 text 字符串和 notes 对象")
    clips = []
    for key, name in RATES:
        path = folder / f"{key}.wav"
        with wave.open(str(path)) as wav:
            if wav.getframerate() != 22050:
                raise ValueError(f"{path} 需要 22050 Hz WAV")
        clips.append(clip(path, key, name, str(notes.get(key, ""))))
    data = json.dumps({"text": text, "clips": clips}, ensure_ascii=False, separators=(",", ":"))
    template = Path(__file__).with_name("ganyu.html").read_text(encoding="utf-8")
    marker = "__GANYU_CLIPS__"
    if template.count(marker) != 1:
        raise ValueError("甘雨试听页模板缺少唯一的数据插槽")
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(template.replace(marker, data.replace("<", r"\u003c")), encoding="utf-8")
    print(f"{output} · {len(clips)} 条 · {sum(c['duration'] for c in clips):.1f} 秒")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("audio_dir", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    build(args.audio_dir, args.output)
