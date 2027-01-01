"""One local SenseVoice model per app. WAV frames in, one JSON line out."""
from io import BytesIO
import json
from pathlib import Path
import sys

import numpy as np
import sherpa_onnx
import soundfile as sf


MODEL = Path.home() / "Models/Xideng-Jingjing/work/asr/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17"


def decode(recognizer, wav):
    with sf.SoundFile(BytesIO(wav)) as audio:
        if (audio.format not in ("WAV", "WAVEX", "RF64") or audio.channels != 1 or
                audio.samplerate != 16000 or not 0 < audio.frames <= 21 * 16000):
            raise ValueError("Unexpected recording format")
        samples = audio.read(dtype="float32")
    if not np.isfinite(samples).all():
        raise ValueError("Invalid sample")
    if samples.size < 400 or not np.any(samples):
        return ""
    stream = recognizer.create_stream()
    stream.accept_waveform(16000, samples)
    recognizer.decode_stream(stream)
    return stream.result.text.strip()


def main():
    recognizer = sherpa_onnx.OfflineRecognizer.from_sense_voice(
        model=str(MODEL / "model.int8.onnx"), tokens=str(MODEL / "tokens.txt"),
        language="zh", provider="cpu", num_threads=2, use_itn=False,
    )
    source = sys.stdin.buffer
    while header := source.readline(64):
        request, length = header.decode("ascii").strip().split()
        size = int(length)
        if len(request) != 36 or not 0 < size <= 1048576:
            return 1
        wav = source.read(size)
        if len(wav) != size:
            return 1
        result = decode(recognizer, wav)
        print(json.dumps(dict(id=request, text=result)), flush=True)
        del wav, result
    return 0


if __name__ == "__main__":
    sys.exit(main())
