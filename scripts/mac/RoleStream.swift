import AVFoundation
import Foundation

private enum SpeechFailure: Error { case unavailable, malformed, interrupted }

enum RoleEngine: String {
    case jingjing, ganyu
    var rate: Int { self == .jingjing ? 24000 : 22050 }

    static func find(_ voice: String) -> RoleEngine? {
        switch voice {
        case "jingjing-natural", "jingjing-tease", "jingjing-happy",
             "jingjing-shy", "jingjing-cling", "jingjing-sad": return .jingjing
        case "ganyu-normal", "ganyu-slow", "ganyu-fast": return .ganyu
        default: return nil
        }
    }

    // The synthesizers limit one request to 80 scalars. The limit must never
    // silently discard the remainder of a model answer.
    static func lines(_ text: String) -> [String] {
        let clean = text.split(whereSeparator: { $0.isWhitespace }).joined(separator: " ")
        let scalars = clean.unicodeScalars.filter { !CharacterSet.controlCharacters.contains($0) }
        var remaining = Array(scalars)[...]
        var result: [String] = []
        while !remaining.isEmpty {
            var count = min(80, remaining.count)
            if remaining.count > 80 {
                let candidates = remaining.prefix(76).dropFirst(19)
                for stops in ["。！？!?","，,；;：:、"," "] {
                    if let cut = candidates.lastIndex(where: {stops.unicodeScalars.contains($0)}) {
                        count = cut - remaining.startIndex + 1
                        break
                    }
                }
            }
            let part = String(String.UnicodeScalarView(remaining.prefix(count))).trimmingCharacters(in:.whitespaces)
            if part.contains(where: { $0.isLetter || $0.isNumber }) { result.append(part) }
            remaining = remaining.dropFirst(count)
        }
        return result
    }
}

// Buffer by audio duration, not packet count. If generation cannot keep up,
// wait for the entire segment instead of repeatedly running the device dry.
struct SpeechReserve {
    private var first: (time: Double, audio: Double)?
    private(set) var waitForEnd = false
    let role: RoleEngine

    mutating func ready(at time: Double, audio: Double) -> Bool {
        guard !waitForEnd else {return false}
        if first == nil { first = (time, audio) }
        guard let first, audio >= (role == .jingjing ? 1.20 : 1.45) else {return false}
        let added = audio - first.audio
        if added >= 0.6 && time - first.time >= 0.93 * added {
            // Allow a single slow startup packet. Recheck with more samples.
            if audio < 2.4 {return false}
            waitForEnd = true
            return false
        }
        return true
    }
}

// One model at a time. A single reader drains even a cancelled reply up to
// its zero marker. A replacement turn can never consume the old voice's tail.
@MainActor final class RoleWorker {
    let kind: RoleEngine
    private let process = Process()
    private let input = Pipe(), output = Pipe()
    private var watchdog: Task<Void, Never>?
    private var active: UUID?
    private var cancelled = false
    private var closed = false
    var available: Bool { !closed && process.isRunning }

    init(_ kind: RoleEngine, resources: URL) throws {
        self.kind = kind
        switch kind {
        case .jingjing:
            process.executableURL = resources.appendingPathComponent("breeze-stream")
        case .ganyu:
            process.executableURL = FileManager.default.homeDirectoryForCurrentUser
                .appendingPathComponent("Models/Xideng-Ganyu/.venv/bin/python")
            let script = resources.appendingPathComponent("ganyu_stream.py")
            guard FileManager.default.fileExists(atPath: script.path) else {throw SpeechFailure.unavailable}
            process.arguments = ["-I","-B","-u",script.path]
        }
        process.standardInput = input
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        _ = fcntl(input.fileHandleForWriting.fileDescriptor, F_SETNOSIGPIPE, 1)
        try process.run()
    }

    func shutdown() {
        guard !closed else {return}
        closed = true
        watchdog?.cancel()
        try? input.fileHandleForWriting.close()
        if process.isRunning { process.terminate() }
    }

    func interrupt(_ id: UUID? = nil) {
        guard available, active != nil, id == nil || id == active, !cancelled else {return}
        cancelled = true
        do { try input.fileHandleForWriting.write(contentsOf: Data("!\n".utf8)) }
        catch { shutdown() }
    }

    typealias Frames = AsyncThrowingStream<Data, Error>

    func generate(_ voice: String, line: String, id: UUID) async throws -> Frames {
        guard RoleEngine.find(voice) == kind, RoleEngine.lines(line) == [line] else {throw SpeechFailure.malformed}
        let deadline = ContinuousClock.now + .seconds(3)
        while active != nil && available {
            if .now >= deadline {shutdown(); break}
            try await Task.sleep(for:.milliseconds(12))
        }
        try Task.checkCancellation()
        guard available else {throw SpeechFailure.unavailable}
        let style = voice.dropFirst(kind.rawValue.count + 1)
        do {try input.fileHandleForWriting.write(contentsOf: Data("\(style)\t\(line)\n".utf8))}
        catch {shutdown(); throw error}
        active = id
        cancelled = false
        watchdog = Task { [weak self] in
            try? await Task.sleep(for:.seconds(45))
            if !Task.isCancelled, self?.active == id {self?.shutdown()}
        }
        let reader = output.fileHandleForReading
        let (frames, sink) = Frames.makeStream()
        let limit = kind.rate * 2 * 120
        Task.detached(priority:.userInitiated) { [self] in
            do {
                try Self.readFrames(reader, limit:limit, sink:sink)
                await self.finished(id, failed:false)
                sink.finish()
            } catch {
                await self.finished(id, failed:true)
                sink.finish(throwing:error)
            }
        }
        return frames
    }

    private func finished(_ id: UUID, failed: Bool) {
        guard active == id else {return}
        active = nil
        watchdog?.cancel()
        if failed { shutdown() }
    }

    private nonisolated static func readFrames(_ file: FileHandle, limit: Int, sink: Frames.Continuation) throws {
        func exact(_ length: Int) throws -> Data {
            var data = Data(capacity:length)
            while data.count < length {
                guard let bytes = try file.read(upToCount:length-data.count), !bytes.isEmpty else {
                    throw SpeechFailure.interrupted
                }
                data.append(bytes)
            }
            return data
        }
        var remaining = limit
        while true {
            let header = try exact(4)
            let size = Int(UInt32(littleEndian:header.withUnsafeBytes { $0.loadUnaligned(as:UInt32.self) }))
            guard size > 0 else {return}
            guard size.isMultiple(of:2), size <= min(remaining, 1_048_576) else { throw SpeechFailure.malformed }
            remaining -= size
            sink.yield(try exact(size))
        }
    }
}

// Keep one audio graph for the utterance. Scheduling each upcoming buffer on
// this player avoids opening a new output device between adjacent phrases.
@MainActor final class PCMPlayback {
    private let engine: AVAudioEngine
    private let node = AVAudioPlayerNode()
    private let format: AVAudioFormat
    private var queued = 0
    private var played = 0
    private var total = 0
    private(set) var started = false

    init(rate: Int, volume: Float, engine: AVAudioEngine = AVAudioEngine()) throws {
        self.engine = engine
        guard let format = AVAudioFormat(standardFormatWithSampleRate: Double(rate), channels:1) else {
            throw SpeechFailure.unavailable
        }
        self.format = format
        node.volume = volume
        engine.attach(node)
        engine.connect(node,to:engine.mainMixerNode,format:format)
    }

    func enqueue(_ data: Data) throws {
        let count = data.count / 2
        guard count > 0, let buffer = AVAudioPCMBuffer(pcmFormat:format,frameCapacity:AVAudioFrameCount(count)),
              let samples = buffer.floatChannelData?[0] else {throw SpeechFailure.malformed}
        buffer.frameLength = AVAudioFrameCount(count)
        data.withUnsafeBytes { raw in
            for i in 0..<count {
                samples[i] = Float(Int16(littleEndian:raw.loadUnaligned(fromByteOffset:i*2,as:Int16.self))) / 32768
            }
        }
        if queued == 0 {
            let output = engine.outputNode.outputFormat(forBus:0)
            guard output.channelCount > 0, output.sampleRate > 0 else {throw SpeechFailure.unavailable}
            engine.prepare()
            try engine.start()
        }
        guard engine.isRunning else {throw SpeechFailure.interrupted}
        queued += 1
        total += count
        Self.schedule(node, buffer) { [weak self] in self?.played += 1 }
    }

    // AVFoundation invokes this completion on its own queue.
    private nonisolated static func schedule(_ node: AVAudioPlayerNode, _ buffer: AVAudioPCMBuffer,
                                             completed: @escaping @MainActor @Sendable () -> Void) {
        node.scheduleBuffer(buffer,completionCallbackType:node.engine?.isInManualRenderingMode == true ? .dataRendered : .dataPlayedBack) { _ in
            DispatchQueue.main.async { completed() }
        }
    }

    var seconds: Double { Double(total) / format.sampleRate }

    func begin() throws {
        guard !started, engine.isRunning, total > 0 else {throw SpeechFailure.unavailable}
        node.play()
        started = true
    }

    func drain() async throws {
        let deadline = ContinuousClock.now + .seconds(seconds+3)
        while played < queued {
            guard engine.isRunning, .now < deadline else {throw SpeechFailure.interrupted}
            try await Task.sleep(for:.milliseconds(20))
        }
    }

    func stop() {
        if started {node.stop()}
        engine.stop()
    }
}

@MainActor final class RoleStream {
    private var worker: RoleWorker?
    private var playback: PCMPlayback?
    private var expiry: Task<Void,Never>?
    private let resources: URL
    var continuous = false {
        didSet { if oldValue != continuous { scheduleExpiry() } }
    }
    init(resources: URL = Bundle.main.resourceURL!) { self.resources = resources }

    func prepare(_ voice: String) {
        guard let kind = RoleEngine.find(voice) else {shutdown(); return}
        if worker?.kind != kind || worker?.available != true {
            shutdown()
            worker = try? RoleWorker(kind,resources:resources)
        }
        scheduleExpiry()
    }

    private func scheduleExpiry() {
        expiry?.cancel()
        guard worker != nil, !continuous, playback == nil else {return}
        expiry = Task { [weak self] in
            do {try await Task.sleep(for:.seconds(120))} catch {return}
            self?.shutdown()
        }
    }

    func stop() {
        worker?.interrupt()
        if let playback {
            playback.stop()
            self.playback = nil
            scheduleExpiry()
        }
    }

    func shutdown() {
        stop()
        expiry?.cancel()
        worker?.shutdown()
        worker = nil
    }

    // Before the first audible frame a failure can safely use full-WAV fallback.
    // Once playback starts, never replay already heard speech after a failure.
    func play(_ lines: [String], voice: String, volume: Float, complete: Bool, onStart: () -> Void) async throws -> Bool {
        guard !lines.isEmpty else {return false}
        prepare(voice)
        guard let worker else {return false}
        let id = UUID()
        var started = false
        defer {worker.interrupt(id)}
        do {
            try Task.checkCancellation()
            let player = try PCMPlayback(rate:worker.kind.rate,volume:volume)
            playback = player
            expiry?.cancel()
            defer {
                if playback === player {
                    player.stop()
                    playback = nil
                    scheduleExpiry()
                }
            }
            func begin() throws {
                try player.begin()
                started = true
                onStart()
            }
            let clock = ContinuousClock.now
            var reserve = SpeechReserve(role:worker.kind)
            let headPad = 0.08
            let silence = { (seconds: Double) in
                Data(repeating:0,count:Int(seconds * Double(worker.kind.rate))*2)
            }
            var hasAudio = false
            for line in lines {
                try Task.checkCancellation()
                let frames = try await worker.generate(voice,line:line,id:id)
                var received = false
                for try await bytes in frames {
                    try Task.checkCancellation()
                    guard playback === player else {throw CancellationError()}
                    if !hasAudio { try player.enqueue(silence(headPad)) }
                    hasAudio = true
                    received = true
                    try player.enqueue(bytes)
                    if !started && !complete {
                        let elapsed = clock.duration(to:.now).components
                        let t = Double(elapsed.seconds) + Double(elapsed.attoseconds) * 1e-18
                        if reserve.ready(at:t,audio:player.seconds-headPad) {try begin()}
                    }
                }
                try Task.checkCancellation()
                guard playback === player else {throw CancellationError()}
                guard received else {throw SpeechFailure.interrupted}
                if !started && !complete && reserve.waitForEnd { try begin() }
            }
            // Preserve the last consonant when a Bluetooth output drains.
            try player.enqueue(silence(0.14))
            if !started {try begin()}
            try await player.drain()
            return true
        } catch {
            try Task.checkCancellation()
            if error is CancellationError {throw error}
            if started {throw ChatError("播报中断，请检查音频输出。")}
            return false
        }
    }
}
