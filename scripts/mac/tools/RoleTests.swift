import Foundation
import AVFoundation

// Run real models with synthetic questions. Offline rendering, no mic, no output device.
struct ChatError: Error { init(_ message: String) {} }

@main @MainActor struct RoleTests {
    static func seconds(_ since: ContinuousClock.Instant) -> Double {
        let c = since.duration(to:.now).components
        return Double(c.seconds) + Double(c.attoseconds) * 1e-18
    }

    static func main() async throws {
        let resources = URL(fileURLWithPath:CommandLine.arguments[1]).appendingPathComponent("Contents/Resources")
        let line = "还差三只狗头人歹徒，打完回北郡找治安官玛克布莱德交任务。"
        let prefixed = "好。打开你的任务日志并在右边的任务追踪里找到当前这条任务后再沿着地图上的道路返回北郡修道院找治安官交任务。"
        precondition(RoleEngine.lines(" \n你好\t世界。 ") == ["你好 世界。"])
        for long in ["好的。" + String(repeating:"音",count:80), String(repeating:"音",count:161),
                     line + prefixed + line + prefixed + line] {
            let parts = RoleEngine.lines(long)
            precondition(parts.joined() == long && parts.allSatisfy { $0.unicodeScalars.count <= 80 })
        }
        var slow = SpeechReserve(role:.jingjing)
        for i in 1...15 {
            precondition(!slow.ready(at:Double(i) * 0.36,audio:Double(i) * 0.30))
        }
        precondition(slow.waitForEnd)
        var burst = SpeechReserve(role:.ganyu)
        precondition(!burst.ready(at:0.105,audio:0.77))
        precondition(burst.ready(at:1.553,audio:8.58))
        print("PASS long answer coverage, burst and slow production")
        for voice in ["ganyu-fast","jingjing-cling"] {
            let kind = RoleEngine.find(voice)!
            let worker = try RoleWorker(kind,resources:resources)
            defer {worker.shutdown()}
            let id = UUID()
            let cold = ContinuousClock.now
            var cancel: ContinuousClock.Instant?
            for try await _ in try await worker.generate(voice,line:line,id:id) {
                if cancel == nil {
                    cancel = .now
                    worker.interrupt(id)
                }
            }
            guard let cancel else {fatalError("failed to load role")}
            print(voice,"cold",cold.duration(to:cancel),"cancel",cancel.duration(to:.now))
            let samples = kind == .ganyu ? [prefixed, line] : [line,"狗头人歹徒还差三只，打完就可以回北郡交任务了。"]
            for text in samples {
                let engine = AVAudioEngine()
                let format = AVAudioFormat(standardFormatWithSampleRate:16000,channels:1)!
                try engine.enableManualRenderingMode(.offline,format:format,maximumFrameCount:4096)
                let player = try PCMPlayback(rate:kind.rate,volume:0.8,engine:engine)
                defer {player.stop()}
                let start = ContinuousClock.now
                var began: Double?
                var reserve = SpeechReserve(role:kind)
                var frames = 0, starvation = 0.0
                for try await pcm in try await worker.generate(voice,line:text,id:UUID()) {
                    let now = seconds(start)
                    if let began { starvation = max(starvation, now-began-player.seconds) }
                    try player.enqueue(pcm)
                    frames += 1
                    if !player.started && reserve.ready(at:now,audio:player.seconds) {
                        try player.begin()
                        began = seconds(start)
                    }
                }
                if !player.started {try player.begin(); began = seconds(start)}
                let full = seconds(start)
                precondition(frames > 1 && player.seconds > 0.5)
                let buffer = AVAudioPCMBuffer(pcmFormat:format,frameCapacity:4096)!
                var peak: Float = 0
                var samples = 0, first = Int.max, last = 0
                for _ in 0..<(Int(player.seconds * 16000)/4096 + 5) {
                    let status = try engine.renderOffline(4096,to:buffer)
                    if status == .success {
                        let values = UnsafeBufferPointer(start:buffer.floatChannelData![0],count:Int(buffer.frameLength))
                        for value in values {
                            if abs(value) > 0.005 { first = min(first,samples); last = samples }
                            peak = max(peak,abs(value))
                            samples += 1
                        }
                    }
                }
                precondition(peak > 0.001 && peak < 1.0 && samples >= Int(player.seconds*16000))
                precondition(first < 16000 && last > Int(player.seconds*16000)-16000)
                try await player.drain()
                print("PASS",voice,text.count,"ready",began!,"total",full,"audio",player.seconds,
                      "mono 16kHz peak",peak,"gap",starvation)
                precondition(starvation < 0.01)
            }
        }
    }
}
