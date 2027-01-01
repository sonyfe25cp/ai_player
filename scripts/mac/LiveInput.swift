import AVFoundation
import CoreAudio

private struct LiveInputError: LocalizedError {
    let reason: String
    var errorDescription: String? { reason }
    init(_ reason: String) { self.reason = reason }
}

// One converter per capture. Only the serial queue touches the converter after
// initialization, and each queued PCM buffer is an exclusive copy of a tap buffer.
private final class InputConverter: @unchecked Sendable {
    private struct OwnedPCM: @unchecked Sendable { let audio: AVAudioPCMBuffer }
    private let converter: AVAudioConverter
    private let queue = DispatchQueue(label: "xideng.mic.convert", qos: .userInitiated)
    private let slots = DispatchSemaphore(value: 8)
    private let deliver: @MainActor @Sendable (Result<[Int16], LiveInputError>) -> Void

    init(_ input: AVAudioFormat,
         deliver: @escaping @MainActor @Sendable (Result<[Int16], LiveInputError>) -> Void) throws {
        guard input.sampleRate.isFinite, (8000...384000).contains(input.sampleRate),
              input.channelCount > 0,
              let output = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 16000,
                                         channels: 1, interleaved: false),
              let converter = AVAudioConverter(from: input, to: output)
        else { throw LiveInputError("无法转换麦克风格式，请检查输入设备。") }
        converter.downmix = true
        self.converter = converter
        self.deliver = deliver
    }

    // Create the callback outside MainActor. Engine taps run on an audio thread.
    func install(on input: AVAudioInputNode, frames: AVAudioFrameCount) throws {
        #if compiler(>=6.4)
        if #available(macOS 27.0, *) {
            try input.installAudioTap(onBus: 0, bufferSize: frames, format: nil) { [self] block, _ in
                enqueue(AVAudioPCMBuffer(copying: block))
            }
            return
        }
        #endif
        input.installTap(onBus: 0, bufferSize: frames, format: nil) { [self] block, _ in
            enqueue(block.copy() as? AVAudioPCMBuffer)
        }
    }

    // Bound both conversion and delivery. Never stall the audio thread or let
    // a blocked UI build up a recording that could be submitted minutes later.
    private func enqueue(_ audio: AVAudioPCMBuffer?) {
        guard let audio, slots.wait(timeout: .now()) == .success else {
            DispatchQueue.main.async { [deliver] in
                deliver(.failure(LiveInputError("麦克风数据积压，请重新开启连续语音。")))
            }
            return
        }
        let owned = OwnedPCM(audio: audio)
        queue.async { [self] in
            let result = convert(owned.audio)
            DispatchQueue.main.async { [slots, deliver] in
                slots.signal()
                deliver(result)
            }
        }
    }

    private func convert(_ audio: AVAudioPCMBuffer) -> Result<[Int16], LiveInputError> {
        let format = converter.inputFormat
        guard audio.format == format else {
            return .failure(LiveInputError("麦克风格式已变更，请重新开启连续语音。"))
        }
        if audio.frameLength == 0 { return .success([]) }
        // Pull 5 ms at a time until the converter actually runs dry. A single
        // convert call may fill entirely from pending data without asking for
        // this tap's input, especially when hardware changes its block size.
        guard let output = AVAudioPCMBuffer(pcmFormat: converter.outputFormat, frameCapacity: 80) else {
            return .failure(LiveInputError("无法分配麦克风缓冲区。"))
        }
        var supplied = false
        var samples = [Int16]()
        samples.reserveCapacity(Int(Double(audio.frameLength) * 16000 / format.sampleRate))
        var error: NSError?
        while true {
            let status = converter.convert(to: output, error: &error) { _, request in
                if supplied { request.pointee = .noDataNow; return nil }
                supplied = true
                request.pointee = .haveData
                return audio
            }
            guard error == nil,
                  (status == .haveData && output.frameLength > 0) || (status == .inputRanDry && supplied),
                  let channel = output.int16ChannelData?[0] else {
                return .failure(LiveInputError("麦克风音频转换失败，请重新开启连续语音。"))
            }
            samples.append(contentsOf: UnsafeBufferPointer(start: channel, count: Int(output.frameLength)))
            if status == .inputRanDry { break }
        }
        return .success(samples)
    }
}

@MainActor
final class LiveInput {
    private var engine: AVAudioEngine?
    private var watchdog: Task<Void, Never>?
    private var lastSamples = ContinuousClock.now

    // Read the route only. Switching the default device requires a new session.
    private static func defaultInput() -> AudioDeviceID? {
        var address = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyDefaultInputDevice,
            mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
        var id = AudioDeviceID(kAudioObjectUnknown)
        var size = UInt32(MemoryLayout.size(ofValue: id))
        guard AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &address,
                                         0, nil, &size, &id) == noErr,
              id != kAudioObjectUnknown else { return nil }
        return id
    }

    func start(onSamples: @escaping @MainActor ([Int16]) -> Void,
               onError: @escaping @MainActor (String) -> Void) throws {
        stop()
        guard AVCaptureDevice.authorizationStatus(for: .audio) == .authorized else {
            throw LiveInputError("请先允许溪灯访问麦克风。")
        }
        guard let device = Self.defaultInput() else {
            throw LiveInputError("没有检测到麦克风，请检查输入设备。")
        }
        let engine = AVAudioEngine()
        let node = engine.inputNode
        let format = node.outputFormat(forBus: 0)
        let interrupted = "麦克风已断开或输入发生变化，请重新检测并开启连续语音。"
        let converter = try InputConverter(format) { [weak self, weak engine] result in
            // Late samples from a stopped engine must never cross a user stop or restart.
            guard let self, let engine, self.engine === engine else { return }
            guard engine.isRunning, Self.defaultInput() == device else {
                self.stop()
                onError(interrupted)
                return
            }
            switch result {
            case .success(let samples):
                guard !samples.isEmpty else { return }
                self.lastSamples = .now
                onSamples(samples)
            case .failure(let error):
                self.stop()
                onError(error.reason)
            }
        }
        try converter.install(on: node, frames: AVAudioFrameCount(format.sampleRate / 10))
        self.engine = engine
        do {
            engine.prepare()
            try engine.start()
        } catch {
            stop()
            throw LiveInputError("无法启动麦克风，请检查输入设备和录音权限。")
        }
        lastSamples = .now
        watchdog = Task { [weak self, weak engine] in
            while !Task.isCancelled {
                do { try await Task.sleep(for: .seconds(1)) } catch { return }
                guard let self, let engine, self.engine === engine else { return }
                if !engine.isRunning || Self.defaultInput() != device ||
                   self.lastSamples.duration(to: .now) > .seconds(3) {
                    self.stop()
                    onError(interrupted)
                    return
                }
            }
        }
    }

    func stop() {
        watchdog?.cancel()
        watchdog = nil
        guard let current = engine else { return }
        engine = nil
        current.inputNode.removeTap(onBus: 0)
        current.stop()
    }

    deinit {
        watchdog?.cancel()
        engine?.inputNode.removeTap(onBus: 0)
        engine?.stop()
    }
}
