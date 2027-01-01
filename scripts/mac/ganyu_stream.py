"""Xideng's private Ganyu worker. One request at a time on inherited pipes."""
import io
import os
from pathlib import Path
import re
import select
import struct
import sys
import wave

# Keep the Mandarin-only model's pronunciation rules in sync with xideng.rs.
NAMES = {
    "NPC": "任务人物", "WOW": "魔兽世界", "BOSS": "首领", "DPS": "输出",
    "BUFF": "增益", "AOE": "范围伤害", "PVP": "玩家对战", "PVE": "副本战斗",
    "ID": "编号", "CD": "冷却", "AI": "人工智能",
}
END = struct.pack("<I", 0)
# A zero packet indicates a complete answer. After some PCM was sent, a
# truncated reply must instead fail the reader's bounded frame-size check.
INTERRUPTED = struct.pack("<I", 0xffffffff)
RATE = 22050
BLOCK = 11024


def narration(text):
    # Enforce the caller's input limit before expanding acronyms. Applying it
    # after expansion could silently drop an otherwise valid final sentence.
    if len(text) > 80:
        return ""
    text = text.translate(str.maketrans("abcdefghijklmnopqrstuvwxyz", "ABCDEFGHIJKLMNOPQRSTUVWXYZ"))
    for key, spoken in NAMES.items():
        text = text.replace(key, spoken)
    text = re.sub("[、；:：·…—]", "，", text)
    text = re.sub("[^一-龥0-9，。？！.,?!]", "", text)
    return text if any(c.isalnum() for c in text) else ""


def phrases(text):
    """Keep normal sentences intact so VITS preserves prosody across commas."""
    for sentence in re.findall(r"[^。?!？！]+[。?!？！]*", text):
        if not any(c.isalnum() for c in sentence):
            continue
        while len(sentence) > 35:
            boundaries = [m.end() for m in re.finditer("[,，]+", sentence)
                          if not (m.start() and m.end() < len(sentence)
                                  and sentence[m.start()-1].isdigit() and sentence[m.end()].isdigit())
                          and sum(c.isalnum() for c in sentence[:m.start()]) >= 9
                          and sum(c.isalnum() for c in sentence[m.end():]) >= 9]
            if not boundaries:
                break
            boundary = min(boundaries, key=lambda end: abs(end - 21))
            yield sentence[:boundary]
            sentence = sentence[boundary:]
        yield sentence


def synthesize(speak, style, text):
    parts = list(phrases(text))
    if not parts:
        raise ValueError
    pending = bytearray()
    started = False
    for index, phrase in enumerate(parts):
        # Check for pending cancellation before every blocking model call.
        yield None
        raw = speak(style, phrase)
        with wave.open(io.BytesIO(raw)) as wav:
            if (wav.getframerate(), wav.getnchannels(), wav.getsampwidth()) != (RATE, 1, 2):
                raise ValueError
            data = wav.readframes(wav.getnframes())
            if not data or len(data) != wav.getnframes() * 2:
                raise ValueError
        # ganyu.load() pads individual requests by 60 ms at the start and
        # 200 ms at sentence ends. Never trim through non-silent samples.
        lead, tail = int(RATE * .06) * 2, int(RATE * .12) * 2
        if index and len(data) > lead and not any(data[:lead]):
            data = data[lead:]
        if phrase.endswith(("，", ",")) and len(data) > tail and not any(data[-tail:]):
            data = data[:-tail]
        pending.extend(data)
        # A very short lead-in ("好。") can finish playing before the next
        # blocking VITS call returns. Reserve enough audio for the longest
        # remaining call, allowing 70 ms/character and some scheduler jitter.
        if not started and index + 1 < len(parts):
            reserve = .30 + .07 * max(map(len, parts[index+1:]))
            if len(pending) < reserve * RATE * 2:
                continue
        started = True
        for start in range(0, len(pending), BLOCK):
            yield bytes(pending[start:start + BLOCK])
        pending.clear()


def serve(roles, speak, vocab, source, output):
    # Unbuffered input keeps a following cancellation visible to select().
    line = source.readline(4097)
    while line:
        if line == b"!\n":
            line = source.readline(4097)
            continue
        if not line.endswith(b"\n"):
            while line and not line.endswith(b"\n"):
                line = source.readline(4097)
            line = b""
        current, line = line, None
        emitted = False
        try:
            style, text = current[:-1].decode("utf8").split("\t", 1)
            text = narration(text)
            if style not in roles.SPEEDS or not text:
                raise ValueError
            # Reject unsupported words before emitting a partial answer.
            roles.prepare(text, vocab)
            for pcm in synthesize(speak, style, text):
                if line is None and select.select([source], [], [], 0)[0]:
                    line = source.readline(4097)
                    if line == b"!\n":
                        line = None
                        break
                if pcm is None:
                    continue
                output.write(struct.pack("<I", len(pcm)) + pcm)
                output.flush()
                emitted = True
        except (ValueError, RuntimeError, wave.Error, EOFError, roles.InvalidText):
            if emitted:
                output.write(INTERRUPTED)
                output.flush()
                return
        output.write(END)
        output.flush()
        if line is None:
            line = source.readline(4097)


def main():
    # Native dependencies may print diagnostics. Keep the protocol clean
    # and avoid writing any synthesized text to logs.
    pipe = os.dup(1)
    with open(os.devnull, "wb") as discard:
        os.dup2(discard.fileno(), 1)
        os.dup2(discard.fileno(), 2)
    sys.path.insert(0, str(Path(__file__).resolve().parent / "roles"))
    import ganyu

    speak = ganyu.load()
    vocab = {entry.split()[0] for entry in
             (ganyu.HOME / "models/zh.txt").read_text(encoding="utf8").splitlines() if entry.strip()}
    with os.fdopen(pipe, "wb") as output, io.FileIO(0, "rb", closefd=False) as source:
        serve(ganyu, speak, vocab, source, output)


if __name__ == "__main__":
    try:
        main()
    except BrokenPipeError:
        pass
