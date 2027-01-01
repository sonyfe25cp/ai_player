import Foundation

// swiftc -O -parse-as-library ASR.swift tools/ASRTests.swift -o "$out/test"
// "$out/test" "$PWD/asr.py" /path/to/live-fixtures
@main @MainActor struct ASRTests {
    static func main() async throws {
        precondition(CommandLine.arguments.count == 3)
        let python = FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Models/Xideng-Jingjing/work/asr/.venv/bin/python")
        let script = URL(fileURLWithPath: CommandLine.arguments[1])
        let dir = URL(fileURLWithPath: CommandLine.arguments[2])
        let question = try Data(contentsOf: dir.appendingPathComponent("question.wav"))
        let follow = try Data(contentsOf: dir.appendingPathComponent("follow.wav"))
        let stop = try Data(contentsOf: dir.appendingPathComponent("stop.wav"))
        var silence = question
        silence.resetBytes(in: 44..<silence.count)

        let worker = LocalASR(python: python, script: script)
        worker.warmUp()
        func run(_ data: Data) async throws -> String {
            try await worker.recognize(data) { preconditionFailure("unexpected fallback") }
        }
        let cold = try await run(question)
        precondition(cold.contains("狗头人"))
        let empty = try await run(silence)
        precondition(empty.isEmpty)
        for (clip, word) in [(question,"狗头人"), (follow,"找谁交"), (stop,"退出连续语音")] {
            let start = ContinuousClock.now
            let transcript = try await run(clip)
            precondition(transcript.contains(word))
            print("PASS warm ASR", start.duration(to: .now))
        }
        let first = Task { try await run(question) }
        let second = Task { try await run(stop) }
        let a = try await first.value, b = try await second.value
        precondition(a.contains("狗头人") && b.contains("退出连续语音"))
        worker.shutdown()
        print("PASS silence and queued requests")

        let temp = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: temp, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: temp) }
        let stub = temp.appendingPathComponent("stub.py")
        let stalled = "import time; time.sleep(30)"
        let other = LocalASR(python: python, script: stub)
        try stalled.write(to: stub, atomically: true, encoding: .utf8)
        let waiting = Task { try await other.recognize(question) { preconditionFailure("cancelled") } }
        try await Task.sleep(for: .milliseconds(100))
        waiting.cancel()
        do {
            _ = try await waiting.value
            preconditionFailure("accepted cancelled output")
        } catch is CancellationError {}
        print("PASS cancellation")
        let active = Task { try await other.recognize(question) { preconditionFailure("shutdown") } }
        try await Task.sleep(for: .milliseconds(100))
        let shutdown = ContinuousClock.now
        other.shutdown()
        do {
            _ = try await active.value
            preconditionFailure("accepted result after shutdown")
        } catch is CancellationError {}
        precondition(shutdown.duration(to: .now) < .seconds(1))
        print("PASS shutdown")
        let stale = """
        import sys
        sys.stdin.buffer.readline()
        print('{"id":"wrong","text":"stale"}',flush=True)
        """
        for script in ["raise SystemExit", stale, stalled] {
            try script.write(to: stub, atomically: true, encoding: .utf8)
            let start = ContinuousClock.now
            let result = try await other.recognize(Data([1])) { "fallback" }
            precondition(result == "fallback")
            let elapsed = start.duration(to: .now)
            if script == stalled { precondition(elapsed >= .seconds(8) && elapsed < .seconds(10)) }
        }
        other.shutdown()
        print("PASS worker EOF, mismatched id, timeout and fallback")
    }
}
