import Foundation

/// One live session owns one capture stream. Recognition is serial and independent
/// of playback or model latency. Never carry audio across sessions.
@MainActor final class LiveConversation {
    typealias Decode = @MainActor ([Int16]) async throws -> String
    private struct Clip {
        let blocks: [[Int16]]
        let references: [String]
    }

    private let input = LiveInput()
    private let decode: Decode?
    private var gate = VoiceSegmenter()
    private var fastEndpoint = false
    private var pendingBlocks: [[Int16]] = []
    private(set) var allowsInterruption = true
    private var awaitingReply = false
    private var queued: [Clip] = []
    private var decoding: Task<Void, Never>?
    private var references: [String] = []
    private var playback = ""
    private var tailUntil: ContinuousClock.Instant?
    private var stopped = false
    private var lastMeter = ContinuousClock.now
    private var captureFile: URL?
    var onText: ((String) -> Void)?
    var onExit: (() -> Void)?
    var onError: ((String) -> Void)?
    var onWarning: ((String) -> Void)?
    var onProgress: ((Float, String) -> Void)?

    init(decode: Decode? = nil) {
        self.decode = decode
    }

    func setFastEndpoint(_ enabled: Bool) {
        fastEndpoint = enabled
        gate = VoiceSegmenter(fast: enabled)
    }

    func configure(interruptible: Bool) { allowsInterruption = interruptible }

    // In turn-taking mode, keep the hardware route open without retaining,
    // transcribing or submitting any microphone buffers while answering.
    func finishReply() {
        guard !allowsInterruption, !stopped else {return}
        awaitingReply = false
        onProgress?(0, "可以说话")
    }

    private func holdForReply() {
        guard !allowsInterruption else {return}
        awaitingReply = true
        gate = VoiceSegmenter(fast:fastEndpoint)
        pendingBlocks.removeAll()
        references.removeAll()
        queued.removeAll()
        onProgress?(0, "回答中 · 暂停识别")
    }

    private static let recognizer = LocalASR(
        python: Chat.asr.deletingLastPathComponent().appendingPathComponent(".venv/bin/python"),
        script: Bundle.main.resourceURL!.appendingPathComponent("asr.py")
    )

    static func warmUp() { recognizer.warmUp() }
    static func shutdown() { recognizer.shutdown() }

    private func transcribe(_ samples:[Int16]) async throws -> String {
        if let decode {return try await decode(samples)}
        let audio = VoiceSegmenter.wav(samples)
        return try await Self.recognizer.recognize(audio) {
            // Only the legacy one-shot tool needs a path on disk.
            let file = FileManager.default.temporaryDirectory
                .appendingPathComponent("xideng-voice-\(UUID().uuidString).wav")
            guard FileManager.default.createFile(atPath:file.path,contents:audio,
                                                 attributes:[.posixPermissions:0o600]) else {
                throw ChatError("无法写入临时语音文件，请检查可用空间。")
            }
            self.captureFile = file
            defer { self.deleteClip() }
            return try await Self.singleShot(file)
        }
    }

    private func deleteClip() {
        if let captureFile {try? FileManager.default.removeItem(at:captureFile)}
        captureFile = nil
    }

    static func recognize(_ file: URL) async throws -> String {
        try Task.checkCancellation()
        let audio = try Data(contentsOf: file)
        return try await recognizer.recognize(audio) { try await singleShot(file) }
    }

    private static func singleShot(_ file: URL) async throws -> String {
        let data: Data
        do {
            let executable = Chat.asr
            data = try await withThrowingTaskGroup(of: Data.self) { group in
                group.addTask { try await LocalCommand.run(executable, [file.path]) }
                group.addTask {
                    try await Task.sleep(for: .seconds(12))
                    throw ChatError("本机转写超时。")
                }
                defer { group.cancelAll() }
                guard let first = try await group.next() else { throw CancellationError() }
                return first
            }
        } catch {
            try Task.checkCancellation()
            // Empty input is normal after coughs, clicks and game sounds.
            if error.localizedDescription.contains("未识别到语音") { return "" }
            throw ChatError("本机转写失败，请检查 SenseVoice 后重新开启。")
        }
        try Task.checkCancellation()
        let fields = String(decoding:data,as:UTF8.self).split(separator:"\t",maxSplits:1,omittingEmptySubsequences:false)
        guard fields.count == 2, fields[0] == file.lastPathComponent else {
            throw ChatError("本机转写返回的结果无效。")
        }
        return fields[1].trimmingCharacters(in:.whitespacesAndNewlines)
    }

    func start() throws {
        guard !stopped else {return}
        try input.start(onSamples:{ [weak self] samples in self?.receive(samples) },
                        onError:{ [weak self] message in self?.fail(message) })
    }

    func stop() {
        guard !stopped else {return}
        stopped = true
        input.stop()
        decoding?.cancel()
        decoding = nil
        deleteClip()
        queued.removeAll()
        pendingBlocks.removeAll()
        references.removeAll()
        playback = ""
        gate = VoiceSegmenter()
    }

    private func fail(_ message: String) {
        guard !stopped else {return}
        stop()
        onError?(message)
    }

    func beganPlaying(_ text: String) {
        playback = text
        tailUntil = nil
    }

    func endedPlaying() {
        guard !playback.isEmpty, tailUntil == nil else {return}
        tailUntil = .now + .milliseconds(650)
    }

    func receive(_ samples: [Int16]) {
        guard !stopped, !awaitingReply else {return}
        let completed = gate.ingestSegments(samples)
        if let tailUntil, .now > tailUntil { playback = "" }
        if !playback.isEmpty && (gate.speaking || !completed.isEmpty) && references.last != playback {
            references.append(playback)
        }
        // Only compare against speech that actually overlapped this clip,
        // even if transcription finishes after the speaker has stopped.
        for part in completed {
            if !part.samples.isEmpty {
                // A short tail at the 20 s boundary can include the last word.
                // Keep that word with its context when the ASR limit permits it.
                if let last = pendingBlocks.last, last.count + part.samples.count <= 21 * 16000 {
                    pendingBlocks[pendingBlocks.count - 1].append(contentsOf: part.samples)
                } else {
                    pendingBlocks.append(part.samples)
                }
            }
            if part.continues {continue}
            guard !pendingBlocks.isEmpty else {continue}
            if queued.count >= 2 {
                queued.removeFirst()
                onWarning?("转写繁忙，跳过了最早等待的一句。")
            }
            queued.append(Clip(blocks:pendingBlocks,references:references))
            pendingBlocks.removeAll()
            references.removeAll()
            drain()
        }
        if !gate.speaking { references.removeAll() }
        if lastMeter.duration(to:.now) >= .milliseconds(85) {
            lastMeter = .now
            let state = gate.speaking ? "正在听 · \(gate.seconds) 秒" :
                (decoding == nil ? (allowsInterruption ? "随时可说" : "可以说话") : "转写中")
            onProgress?(gate.level,state)
        }
    }

    static func isExit(_ text: String) -> Bool {
        let key = String(text.filter { $0.isLetter || $0.isNumber })
        return ["退出连续语音","结束连续语音","停止连续语音","停止聆听","溪灯停止聆听",
                "溪灯退出连续语音","溪灯停止录音","停止录音"].contains(key)
    }

    private func drain() {
        guard decoding == nil, !queued.isEmpty else {return}
        let first = queued.removeFirst()
        decoding = Task { [weak self] in
            guard let self else {return}
            defer { self.decoding = nil }
            do {
                var next: Clip? = first
                while !stopped, let clip = next {
                    defer { next = queued.isEmpty ? nil : queued.removeFirst() }
                    var heard = ""
                    for block in clip.blocks {
                        try Task.checkCancellation()
                        heard += try await transcribe(block)
                    }
                    try Task.checkCancellation()
                    guard !stopped else {return}
                    let key = String(heard.filter { $0.isLetter || $0.isNumber })
                    guard !key.isEmpty else {continue}
                    if clip.references.contains(where:{VoiceSegmenter.isEcho(heard, of:$0)}) {continue}
                    if Self.isExit(heard) {
                        stop()
                        onExit?()
                        return
                    }
                    guard !["嗯","啊","哦","呃","哎","噢","嗯嗯"].contains(key) else {continue}
                    // A lone stray syllable during playback should not cancel a reply.
                    if !clip.references.isEmpty && key.count == 1 && key != "停" {continue}
                    holdForReply()
                    onText?(heard)
                }
            } catch {
                if !Task.isCancelled {fail(error.localizedDescription)}
            }
        }
    }
}
