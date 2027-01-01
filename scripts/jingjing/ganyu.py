"""Personal Mandarin audition of the Ganyu speaker in zomehwh's VITS pack."""
import argparse
import hashlib
import io
import json
from pathlib import Path
import re
import unicodedata
import wave

from server import InvalidText, serve, validate

HOME = Path.home() / "Models" / "Xideng-Ganyu"
PORT = 18889
MODEL = "ganyu-vits"
SPEEDS = {"normal": .55, "slow": .43, "fast": .71}
SID, RATE = 111, 22050
LEXICON_SHA = "aa22a421a2caaf32809bba165fb38814199b96ab48ad55f6696db6dc22a1fecf"


def mandarin(folder):
    # This bilingual release appends Japanese multi-character words, including
    # 工作 and 完成, which otherwise override their individual Mandarin syllables.
    src = (folder / "lexicon.txt").read_bytes()
    if hashlib.sha256(src).hexdigest() != LEXICON_SHA:
        raise ValueError("未识别的中日混合词表，无法确认普通话部分的范围")
    zh = {}
    for line in src.decode("utf8").splitlines()[:21810]:
        parts = line.split()
        if len(parts) > 1:
            zh.setdefault(parts[0], line)
    path = folder / "zh.txt"
    contents = "\n".join(zh.values()) + "\n"
    if not path.exists() or path.read_text(encoding="utf8") != contents:
        path.write_text(contents, encoding="utf8")
    return path, set(zh)


def prepare(text, vocab):
    text = unicodedata.normalize("NFKC", text)
    text = re.sub(r"(?<![0-9])2(?=个|次|只|天|位|条|分钟|小时)", "两", text)
    text = re.sub(r"[\s「」『』《》【】“”‘’（）()\[\]、:;—…~]+", "，", text)
    text = re.sub("[,，]+", "，", text).strip("，")
    if not text or any(c not in vocab and c not in "0123456789，,.!?。" for c in text):
        raise InvalidText("请使用常用汉字、数字和中文标点")
    if re.search("[0-9]{10,}", text):
        raise InvalidText("请把长串数字改写成汉字")
    return text


def load(folder=None):
    import numpy as np
    import sherpa_onnx as onnx

    if folder is None:
        folder = HOME / "models"
    config = json.loads((folder / "config.json").read_text(encoding="utf-8"))
    if config["speakers"][SID] != "甘雨（椰羊）":
        raise ValueError("模型角色表不匹配")
    lexicon, vocab = mandarin(folder)
    vits = onnx.OfflineTtsVitsModelConfig(
        model=str(folder / "vits-hf-zh-jp-zomehwh.onnx"), lexicon=str(lexicon),
        tokens=str(folder / "tokens.txt"), noise_scale=.55, noise_scale_w=.40,
    )
    model = onnx.OfflineTtsModelConfig(vits=vits, num_threads=4, provider="cpu")
    engine = onnx.OfflineTts(onnx.OfflineTtsConfig(model=model, rule_fsts=str(folder / "number.fst")))
    if engine.num_speakers != len(config["speakers"]) or engine.sample_rate != RATE:
        raise ValueError("甘雨模型版本不匹配")

    def speak(style, text):
        sentence = prepare(text, vocab)
        parts = [np.zeros(int(RATE * .06))]
        for segment in re.findall(r"[^。?!]+[。?!]*", sentence):
            if not any(c.isalnum() for c in segment):
                continue
            audio = engine.generate(segment, sid=SID, speed=SPEEDS[style])
            y = np.asarray(audio.samples)
            if not len(y) or not np.isfinite(y).all() or np.abs(y).max() < .001:
                raise RuntimeError("没有有效语音")
            parts.extend((y, np.zeros(int(RATE * .20))))
        if len(parts) == 1:
            raise InvalidText("请先输入台词")
        samples = np.concatenate(parts)
        samples *= .90 / max(.90, np.abs(samples).max())
        result = io.BytesIO()
        with wave.open(result, "wb") as wav:
            wav.setparams((1, 2, RATE, 0, "NONE", ""))
            wav.writeframes((samples * 32767).astype("<i2").tobytes())
        raw = result.getvalue()
        validate(raw, RATE)
        return raw

    return speak


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("preview", type=Path)
    page = parser.parse_args().preview.read_bytes()
    serve(page, PORT, MODEL, SPEEDS, load())
