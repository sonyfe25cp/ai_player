import SwiftUI
import AppKit
import AVFoundation
import UniformTypeIdentifiers

struct Voice: Identifiable, Decodable {
    let id, name: String
}
struct Turn: Encodable {
    let role, content: String
}
struct Request: Encodable {
    let question: String
    let history: [Turn]
    let topic: String
    let scene: String
    let model: String
    let port: UInt16
    let detail: Bool
    let preference: String
    let language: String
}
struct Reply: Decodable {
    let answer, source, topic: String
}
struct Exchange: Identifiable {
    let id = UUID()
    let question: String
    let reply: Reply
}
struct ChatError: LocalizedError {
    let errorDescription: String?
    init(_ text: String) { errorDescription = text }
}

// Drain both pipes concurrently. A WAV response can greatly exceed pipe capacity.
enum LocalCommand {
    static func read(_ pipe: Pipe) async -> Data {
        await withCheckedContinuation { continuation in
            DispatchQueue.global(qos: .userInitiated).async {
                continuation.resume(returning: pipe.fileHandleForReading.readDataToEndOfFile())
            }
        }
    }

    static func run(_ url: URL, _ arguments: [String], input: Data = Data()) async throws -> Data {
        try Task.checkCancellation()
        let task = Process()
        let stdin = Pipe(), stdout = Pipe(), stderr = Pipe()
        task.executableURL = url
        task.arguments = arguments
        task.standardInput = stdin
        task.standardOutput = stdout
        task.standardError = stderr
        try task.run()
        return try await withTaskCancellationHandler {
            async let output = read(stdout)
            async let errors = read(stderr)
            // A failed backend may exit before reading any input.
            _ = fcntl(stdin.fileHandleForWriting.fileDescriptor, F_SETNOSIGPIPE, 1)
            try? stdin.fileHandleForWriting.write(contentsOf: input)
            try? stdin.fileHandleForWriting.close()
            let (data, log) = await (output, errors)
            task.waitUntilExit()
            try Task.checkCancellation()
            guard task.terminationStatus == 0 else {
                let message = String(decoding: log, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
                throw ChatError(message.isEmpty ? "本机服务执行失败，请重试。" : String(message.suffix(320)))
            }
            return data
        } onCancel: {
            if task.isRunning { task.terminate() }
        }
    }
}

@MainActor
final class Chat: ObservableObject {
    enum Phase: String {
        case ready = "就绪", permission = "检查麦克风…", recording = "录音中", transcribing = "本机转写中…"
        case listening = "随时可说", thinking = "正在查找答案…", synthesizing = "正在准备播报…", playing = "正在播报"
    }

    static let manifest = Bundle.main.resourceURL!.appendingPathComponent("local-voices.json")
    static let backend = Bundle.main.bundleURL.appendingPathComponent("Contents/Resources/xideng")
    static let asr = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Models/Xideng-Jingjing/work/asr/transcribe")
    let voices: [Voice]
    @Published var voice: String {
        didSet {
            UserDefaults.standard.set(voice, forKey: "voice")
            if speaking && voice != oldValue {
                if let live { interruptReply(); live.finishReply() }
                else { cancel() }
            }
            if voice != oldValue {
                if prefs.quickVoice { streamed.prepare(voice) }
                else { streamed.shutdown() }
            }
        }
    }
    @Published var pinned = UserDefaults.standard.bool(forKey: "pinned") {
        didSet {
            UserDefaults.standard.set(pinned, forKey: "pinned")
            window?.level = pinned ? .floating : .normal
        }
    }
    let scene = SceneCapture()
    let library = Library()
    let study = StudyLibrary()
    let prefs = Preferences()
    @Published var settings: SettingsPage?
    @Published var shortcut = ""
    @Published var draftFocus = 0
    @Published var floating = false
    var setFloat: ((Bool) -> Void)?
    @Published var continuous = false {
        didSet { streamed.continuous = continuous }
    }
    @Published var loopShortcut = ""
    @Published private(set) var liveStatus = ""
    private var live: LiveConversation?
    private var replyTask: Task<Void,Never>?
    var canInterrupt: Bool { live?.allowsInterruption == true }
    var captureActive: Bool { live != nil || phase == .recording }
    @Published var meter: Float = 0
    @Published var microphone = AVCaptureDevice.default(for: .audio)?.localizedName
    @Published var useScene = true
    @Published var micReport = ""
    private let systemVoice = AVSpeechSynthesizer()
    @Published var exchanges: [Exchange] = []
    @Published var pending = ""
    @Published var draft = ""
    @Published var error = ""
    @Published var hotkeyAvailable = false
    @Published var phase = Phase.ready {
        didSet { updateIcon?(captureActive) }
    }
    @Published var seconds = 20
    var speaking: Bool { phase == .synthesizing || phase == .playing }
    var canStart: Bool { !continuous && (phase == .ready || speaking) }
    weak var window: NSWindow?
    var updateIcon: ((Bool) -> Void)?
    private var worker: Task<Void, Never>?
    private var recorder: AVAudioRecorder?
    private var recordingFile: URL?
    private var player: AVAudioPlayer?
    private let streamed = RoleStream()

    func prepareSpeech() {
        if prefs.quickVoice { streamed.prepare(voice) }
    }

    func shutdownSpeech() {
        streamed.shutdown()
        LiveConversation.shutdown()
    }

    init() {
        let list = (try? JSONDecoder().decode([Voice].self, from: Data(contentsOf: Self.manifest))) ?? []
        voices = list + AVSpeechSynthesisVoice.speechVoices()
            .filter { $0.language.hasPrefix("zh") || $0.language == "en-US" || $0.language == "ja-JP" || $0.language == "ko-KR" }
            .sorted { ($0.language,$0.name) < ($1.language,$1.name) }
            .map { Voice(id:"apple." + $0.identifier, name: $0.name + " · " + $0.language) }
        let choice = UserDefaults.standard.string(forKey: "voice") ?? "jingjing-natural"
        voice = voices.contains { $0.id == choice } ? choice : ""
    }

    func cancel() {
        let liveWasActive = live != nil
        live?.stop()
        live = nil
        replyTask?.cancel()
        replyTask = nil
        liveStatus = ""
        continuous = false
        meter = 0
        stopSpeech()
        worker?.cancel()
        worker = nil
        recorder?.stop()
        recorder = nil
        removeRecording()
        if draft.isEmpty && !liveWasActive { draft = pending }
        pending = ""
        phase = .ready
    }

    func clear() {
        cancel()
        exchanges.removeAll()
        draft = ""
        error = ""
    }

    // Permission, one-shot capture and ordinary turns use one cancellable worker.
    private func start(_ phase: Phase, _ work: @escaping @MainActor () async throws -> Void) {
        cancel()
        self.phase = phase
        error = ""
        worker = Task {
            do {
                try Task.checkCancellation()
                try await work()
            } catch {
                guard !Task.isCancelled else { return }
                self.error = error.localizedDescription
            }
            if !Task.isCancelled {
                if self.live == nil { self.cancel() }
                else { self.worker = nil } // the independent session now owns capture
            }
        }
    }

    func submit() {
        let question = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard canStart, !question.isEmpty else { return }
        draft = ""
        start(.thinking) { try await self.ask(question) }
    }

    private func ask(_ question: String) async throws {
        phase = .thinking
        pending = question
        guard question.count <= 500 else {throw ChatError("提问最多 500 字。")}
        let history = exchanges.suffix(5).flatMap {
            [Turn(role: "user", content: $0.question), Turn(role: "assistant", content: String($0.reply.answer.prefix(500)))]
        }
        let selectedPort = UInt16(prefs.port) ?? 0
        guard selectedPort >= 1024 && !prefs.model.isEmpty else { throw ChatError("请在设置中检查本机端口和模型名称。") }
        let fresh = !scene.running || (scene.updated?.timeIntervalSinceNow ?? -100) > -max(12, scene.interval + 6)
        let context = useScene && fresh ? String(scene.text.prefix(1800)) : ""
        let request = Request(question: question, history: prefs.remember ? history : [],
             topic: prefs.remember ? exchanges.last?.reply.topic ?? "" : "", scene: context,
             model: prefs.model, port: selectedPort, detail: prefs.detail, preference: prefs.preference, language: voiceLanguage)
        prepareSpeech()
        let data = try await LocalCommand.run(Self.backend, ["ask"], input: JSONEncoder().encode(request))
        try Task.checkCancellation()
        let reply = try JSONDecoder().decode(Reply.self, from: data)
        guard !reply.answer.isEmpty else { throw ChatError("没有收到答案，请重试。") }
        pending = ""
        exchanges.append(Exchange(question: question, reply: reply))
        guard !voice.isEmpty && request.language == voiceLanguage else {return}
        try await play(reply.answer)
    }

    private func stopSpeech() {
        streamed.stop()
        systemVoice.stopSpeaking(at: .immediate)
        player?.stop()
        player = nil
    }

    func replay(_ text: String) {
        guard canStart, !voice.isEmpty else { return }
        start(.synthesizing) { try await self.play(text) }
    }

    var voiceName: String { voices.first { $0.id == voice }?.name ?? "仅文字" }

    private var voiceLanguage: String {
        guard voice.hasPrefix("apple."),
              let system = AVSpeechSynthesisVoice(identifier: String(voice.dropFirst(6))) else {return "zh"}
        return String(system.language.prefix(2))
    }

    func previewVoice() {
        let samples = ["en":"Hello, I'm Xideng. Where shall we go today?",
                       "ja":"こんにちは、今日はどこに行きましょうか。",
                       "ko":"안녕하세요. 오늘은 어디로 갈까요?"]
        replay(samples[voiceLanguage] ?? "你好，我是溪灯。冒险途中，记得及时交任务。")
    }

    func refreshMic() { microphone = AVCaptureDevice.default(for: .audio)?.localizedName }

    func importImage() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.image]
        panel.allowsMultipleSelection = false
        panel.message = "选一张任务日志或游戏截图，仅在本机识别。"
        if panel.runModal() == .OK, let url = panel.url { scene.scanFile(url) }
    }

    func fill(_ text: String) {
        draft = text
        settings = nil
        draftFocus += 1
    }

    private func play(_ text: String) async throws {
        try Task.checkCancellation()
        let session = live
        defer { if !Task.isCancelled {session?.endedPlaying()} }
        if voice.hasPrefix("apple.") {
            let line = AVSpeechUtterance(string:text)
            line.voice = AVSpeechSynthesisVoice(identifier: String(voice.dropFirst(6)))
            line.volume = Float(prefs.volume)
            phase = .playing
            session?.beganPlaying(text)
            systemVoice.speak(line)
            try await Task.sleep(for:.milliseconds(180))
            while systemVoice.isSpeaking { try await Task.sleep(for:.milliseconds(80)) }
            return
        }
        phase = .synthesizing
        let lines = RoleEngine.lines(text)
        guard !lines.isEmpty else {throw ChatError("没有可播报的文字。")}
        if prefs.quickVoice {
            let done = try await streamed.play(lines, voice:voice, volume:Float(prefs.volume),
                                               complete:prefs.completePlayback) {
                self.phase = .playing
                session?.beganPlaying(text)
            }
            try Task.checkCancellation()
            if done { return }
        }
        // Each fallback request is limited to 80 characters as well. Prepare
        // every part first so slow synthesis cannot interrupt playback midway.
        var parts: [AVAudioPlayer] = []
        for line in lines {
            try Task.checkCancellation()
            let wav = try await renderSpeech(line)
            try Task.checkCancellation()
            let audio = try AVAudioPlayer(data: wav)
            audio.volume = Float(prefs.volume)
            parts.append(audio)
        }
        phase = .playing
        session?.beganPlaying(text)
        for audio in parts {
            try Task.checkCancellation()
            player = audio
            guard audio.play() else {throw ChatError("无法播放，请检查声音输出。")}
            while audio.isPlaying {try await Task.sleep(for:.milliseconds(25))}
        }
    }

    private func renderSpeech(_ text: String) async throws -> Data {
        // Cancelling the client cannot stop a synthesis already running on the
        // role server. Wait briefly for its single slot, only on explicit 429.
        for attempt in 0...18 {
            do {
                return try await LocalCommand.run(Self.backend, ["speak",Self.manifest.path,voice], input: Data(text.utf8))
            } catch {
                try Task.checkCancellation()
                guard continuous, attempt < 18, error.localizedDescription.contains("HTTP 429") else { throw error }
                try await Task.sleep(for:.milliseconds(350))
            }
        }
        throw ChatError("当前音色繁忙。")
    }

    private func interruptReply() {
        replyTask?.cancel()
        replyTask = nil
        stopSpeech()
        live?.endedPlaying()
        pending = ""
        phase = .listening
    }

    // A confirmed interruption supersedes the old response. If the player
    // added a detail before an answer arrived, keep the unfinished question.
    private func answerLive(_ text: String) {
        guard let session = live else {return}
        let previous = pending
        interruptReply()
        error = ""
        let merged = previous + "。" + text
        let query = previous.isEmpty || merged.count > 500 ? text : merged
        pending = query
        phase = .thinking
        replyTask = Task { [weak self, weak session] in
            guard let self, let session, self.live === session else {return}
            do {
                try Task.checkCancellation()
                try await ask(query)
            } catch {
                if Task.isCancelled {return}
                self.error = error.localizedDescription
            }
            guard !Task.isCancelled && self.live === session else {return}
            self.pending = ""
            self.replyTask = nil
            session.finishReply()
            self.phase = .listening
        }
    }

    func attachLive(_ session: LiveConversation) {
        session.configure(interruptible:prefs.allowInterruption)
        session.setFastEndpoint(prefs.quickVoice)
        live = session
        continuous = true
        liveStatus = canInterrupt ? "随时可说" : "可以说话"
        phase = .listening
        session.onProgress = { [weak self] level, status in
            guard let self else {return}
            self.meter = level
            if self.liveStatus != status { self.liveStatus = status }
        }
        session.onText = { [weak self] text in self?.answerLive(text) }
        session.onExit = { [weak self] in self?.cancel() }
        session.onWarning = { [weak self] message in self?.error = message }
        session.onError = { [weak self] message in
            self?.cancel()
            self?.error = message
        }
    }

    func toggleMic(loop: Bool = false, test: Bool = false) {
        if continuous { cancel(); return }
        if phase == .recording {
            if !loop { recorder?.stop() }
            return
        }
        guard canStart else { return }
        refreshMic()
        micReport = ""
        start(.permission) {
            self.continuous = loop
            guard FileManager.default.isExecutableFile(atPath: Self.asr.path) else {
                throw ChatError("未找到本机转写工具，请用文字提问。")
            }
            guard AVCaptureDevice.default(for: .audio) != nil else {
                throw ChatError("没有检测到麦克风，请接入麦克风或用文字提问。")
            }
            let granted = await AVCaptureDevice.requestAccess(for: .audio)
            try Task.checkCancellation()
            guard granted else { throw ChatError("麦克风权限未开启，可以直接用文字提问。") }
            if !test {
                LiveConversation.warmUp()
                self.prepareSpeech()
            }
            if loop {
                let session = LiveConversation()
                self.attachLive(session)
                do {try session.start()}
                catch {
                    self.cancel()
                    self.error = error.localizedDescription + " 请检查输入设备或改用单次提问。"
                }
                return
            }
            let text = try await self.transcribe(test:test)
            try Task.checkCancellation()
            if !test {try await self.ask(text)}
        }
    }

    private func removeRecording() {
        if let recordingFile { try? FileManager.default.removeItem(at: recordingFile) }
        recordingFile = nil
    }

    private func transcribe(test: Bool) async throws -> String {
        let file = FileManager.default.temporaryDirectory.appendingPathComponent("xideng-\(UUID().uuidString).wav")
        recordingFile = file
        defer { if recordingFile == file { removeRecording() } }
        let mic = try AVAudioRecorder(url: file, settings: [
            AVFormatIDKey: kAudioFormatLinearPCM, AVSampleRateKey: 16000.0,
            AVNumberOfChannelsKey: 1, AVLinearPCMBitDepthKey: 16,
            AVLinearPCMIsFloatKey: false, AVLinearPCMIsBigEndianKey: false
        ])
        recorder = mic
        mic.isMeteringEnabled = true
        let duration: TimeInterval = test ? 3 : 20
        guard mic.record(forDuration: duration) else { throw ChatError("无法开始录音，请改用文字提问。") }
        seconds = Int(duration)
        var peak: Float = -160
        phase = .recording
        while mic.isRecording {
            mic.updateMeters()
            let level = mic.averagePower(forChannel:0)
            peak = max(peak,level)
            meter = max(0, min(1, (level + 60) / 50))
            seconds = max(0, Int(duration) - Int(mic.currentTime))
            try await Task.sleep(for: .milliseconds(100))
        }
        try Task.checkCancellation()
        recorder = nil
        meter = 0
        if test {
            self.micReport = peak < -55 ? "输入过弱，请检查静音开关和输入设备。" : "检测到输入，峰值约 " + String(Int(peak)) + " dB。"
            return ""
        }
        phase = .transcribing
        let text = try await LiveConversation.recognize(file)
        guard !text.isEmpty else { throw ChatError("未识别到问题，请再说一次。") }
        return text
    }
}
