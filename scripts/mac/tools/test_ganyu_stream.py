"""Protocol tests with synthetic PCM only. Run with python3 -I -B tools/test_ganyu_stream.py."""
import io
import os
from pathlib import Path
import struct
import sys
import unittest
import wave

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import ganyu_stream as worker


class Roles:
    SPEEDS = {"normal", "slow", "fast"}
    InvalidText = ValueError

    @staticmethod
    def prepare(text, vocab):
        if "错" in text:
            raise ValueError


class GanyuTests(unittest.TestCase):
    @staticmethod
    def wav(pcm):
        buffer = io.BytesIO()
        with wave.open(buffer, "wb") as sound:
            sound.setparams((1, 2, worker.RATE, 0, "NONE", ""))
            sound.writeframes(pcm)
        return buffer.getvalue()

    def test_pronunciation_and_limits(self):
        self.assertEqual(worker.narration("找「npc」交任务。"), "找任务人物交任务。")
        self.assertEqual(worker.narration("WoW：PVE、DPS"), "魔兽世界，副本战斗，输出")
        self.assertFalse(worker.narration("先去北郡。" + "声" * 80))
        exactly = "先去北郡。" + "声" * 71 + "NPC。"
        self.assertEqual(len(exactly), 80)
        self.assertEqual(worker.narration(exactly), exactly.replace("NPC", "任务人物"))
        self.assertFalse(worker.narration("声" * 81))
        self.assertFalse(worker.narration("abc!"))

    def test_phrases(self):
        text = "嗯，还差三只狗头人歹徒，打完回北郡找治安官交任务。完成了吗？"
        self.assertEqual(list(worker.phrases(text)), [
            "嗯，还差三只狗头人歹徒，打完回北郡找治安官交任务。", "完成了吗？"])
        single = "记得回北郡找治安官玛克布莱德，别忘了。"
        self.assertEqual(list(worker.phrases(single)), [single])
        longer = "先打开你的任务日志，看看当前任务名称，然后找到任务目标，最后返回北郡交任务。"
        groups = list(worker.phrases(longer))
        self.assertEqual("".join(groups), longer)
        self.assertEqual(len(groups), 2)
        amount = "还需要准备差不多有1,200个任务物品才能找到任务目标并最后返回北郡交任务。"
        self.assertEqual(list(worker.phrases(amount)), [amount])

    def test_short_lead_in_waits_and_preserves_samples(self):
        first = b"\x01\x00" * (worker.RATE // 2)
        second = b"\x02\x00" * worker.RATE
        def speak(style, text):
            return self.wav(first if text == "好。" else second)

        for style in Roles.SPEEDS:
            stream = worker.synthesize(speak, style, "好。打开任务日志查看当前目标和进度。")
            self.assertIsNone(next(stream))  # Before first synthesis.
            self.assertIsNone(next(stream))  # Hold first audio through the second call.
            self.assertEqual(b"".join(stream), first + second)

    def test_buffered_answer_still_streams_and_trims_only_padding(self):
        first = b"\x01\x00" * (worker.RATE * 3)
        second = b"\x02\x00" * worker.RATE
        tail = b"\0\0" * int(worker.RATE * .20)
        lead = b"\0\0" * int(worker.RATE * .06)
        def speak(style, text):
            return self.wav(lead + (first if text.endswith("，") else second) + tail)

        text = "先打开你的任务日志，看看当前任务名称，然后找到任务目标，最后返回北郡交任务。"
        pieces = list(worker.synthesize(speak, "normal", text))
        self.assertIsNone(pieces[0])
        self.assertTrue(pieces[1])  # First phrase was long enough to play immediately.
        self.assertEqual(pieces.count(None), 2)
        self.assertEqual(b"".join(p for p in pieces if p is not None),
                         lead + first + tail[:-int(worker.RATE * .12)*2] + second + tail)

    def test_partial_failure_is_not_end_of_speech(self):
        def speak(style, text):
            if text == "再去北郡。":
                raise RuntimeError
            return self.wav(b"\x01\x00" * worker.RATE)

        r, w = os.pipe()
        with io.FileIO(r, "rb") as source, io.FileIO(w, "wb") as writer:
            writer.write("fast\t还差三只。再去北郡。\n".encode())
            writer.close()
            out = io.BytesIO()
            worker.serve(Roles, speak, set(), source, out)
        self.assertGreater(len(out.getvalue()), worker.RATE * 2)
        self.assertTrue(out.getvalue().endswith(worker.INTERRUPTED))

        def truncated(style, text):
            return self.wav(b"\x01\x00" * 4096)[:-2]

        with self.assertRaises(ValueError):
            list(worker.synthesize(truncated, "fast", "还差三只。"))

    def test_cancel_and_reuse(self):
        r, w = os.pipe()
        calls = []
        def speak(style, text):
            calls.append((style, text))
            return self.wav(b"\x01\x00" * 22050)

        with io.FileIO(r, "rb") as source, io.FileIO(w, "wb") as writer:
            writer.write("!\nnormal\t立即停止。\n!\n".encode())
            writer.write(b"normal\t\xff\n")
            writer.write("other\t任务\nslow\t正常。错误。\nfast\t找NPC。\n".encode())
            writer.close()
            out = io.BytesIO()
            worker.serve(Roles, speak, set(), source, out)
        self.assertEqual(calls, [("fast", "找任务人物。")])
        out.seek(0)
        self.assertEqual(out.read(16), worker.END * 4)
        audio = bytearray()
        while True:
            size, = struct.unpack("<I", out.read(4))
            if not size:
                break
            self.assertLessEqual(size, worker.BLOCK)
            self.assertEqual(size % 2, 0)
            audio.extend(out.read(size))
        self.assertEqual(audio, b"\x01\x00" * 22050)
        self.assertEqual(out.read(), b"")


if __name__ == "__main__":
    unittest.main()
