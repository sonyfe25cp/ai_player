import Foundation

/// PCM16 mono at 16 kHz. Keep one instance per explicitly started listening session.
struct VoiceSegmenter {
    struct Segment {
        let samples: [Int16]
        // A 20 s ASR block is not by itself the end of a question.
        let continues: Bool
    }

    private static let rate = 16_000
    private static let frameSize = rate / 50 // 20 ms
    private static let blockSize = 20 * rate
    private let endFrames: Int

    init(fast: Bool = false) {
        self.init(endpointMilliseconds: fast ? 900 : 1000)
    }

    init(endpointMilliseconds: Int) {
        endFrames = (min(3000, max(600, endpointMilliseconds)) + 19) / 20
    }

    private var remainder: [Int16] = []
    private var lead: [[Int16]] = []
    private var levels: [Double] = []
    private var audio: [Int16] = []
    private var releaseGate = 0.0
    private var quietFrames = 0
    private var blocks = 0
    private var hasSignal = false
    private var calibrating = false
    private var background: [Double] = []

    private(set) var level: Float = 0
    var speaking: Bool { blocks > 0 || !audio.isEmpty }
    var seconds: Int { (blocks * Self.blockSize + audio.count) / Self.rate }

    mutating func ingest(_ samples: [Int16]) -> [[Int16]] {
        ingestSegments(samples).compactMap { $0.samples.isEmpty ? nil : $0.samples }
    }

    mutating func ingestSegments(_ samples: [Int16]) -> [Segment] {
        var result: [Segment] = []
        remainder.append(contentsOf: samples)
        var offset = 0
        while offset + Self.frameSize <= remainder.count {
            let end = offset + Self.frameSize
            let frame = Array(remainder[offset..<end])
            consume(frame, into: &result)
            offset = end
        }
        remainder.removeFirst(offset)
        return result
    }

    private mutating func consume(_ frame: [Int16], into result: inout [Segment]) {
        // Both the transient check and the level estimate must ignore DC offset.
        var sum = 0.0, squares = 0.0, high = -32768.0, low = 32767.0
        for sample in frame {
            let x = Double(sample)
            sum += x
            squares += x * x
            high = max(high, x)
            low = min(low, x)
        }
        let count = Double(frame.count)
        let mean = sum / count
        let rms = sqrt(max(0, squares / count - mean * mean))
        let db = 20 * log10(max(1, rms) / 32768)
        level = Float(min(1, max(0, (db + 60) / 50)))
        let strength = max(high - mean, mean - low) > 9 * rms ? 0 : rms

        if !speaking {
            // Preserve 600 ms before the onset test, including soft initial consonants.
            lead.append(frame)
            if lead.count > 40 { lead.removeFirst() }
            levels.append(strength)
            if levels.count > 60 { levels.removeFirst() }
            guard levels.count >= 10 else { return }
            let sorted = levels.sorted()
            let floor = sorted[levels.count / 6]
            let gate = max(90, floor * 2.2)
            let recent = levels.suffix(10)
            var startGate = gate
            if levels.count == 10 && recent.filter({ $0 >= gate }).count < 6 {
                // At startup the noise estimate may be speech itself. A modulated
                // voice can be quieter than the fixed loud-start threshold, whereas
                // a steady fan should never get this lower threshold.
                let varying = sorted[levels.count * 4 / 5] >= max(110, floor * 1.55)
                startGate = min(gate, varying ? max(90, floor * 0.95) : 720)
            }
            guard recent.filter({ $0 >= startGate }).count >= 6 else { return }
            let onset = recent.prefix(while: { $0 < startGate }).count
            audio = lead.suffix(40 - onset).flatMap { $0 }
            calibrating = startGate < gate
            background.removeAll(keepingCapacity: true)
            releaseGate = calibrating ? 90 : gate * 0.76
            quietFrames = recent.reversed().prefix(while: { $0 < releaseGate }).count
            hasSignal = true
            lead.removeAll(keepingCapacity: true)
            levels = Array(recent.suffix(quietFrames))
            return
        }

        // Keep the release threshold and any pause across ASR block boundaries.
        audio.append(contentsOf: frame)
        if calibrating {
            // When speech started before any background samples, don't treat
            // its loud first syllable as the noise floor. Learn only a stable
            // low-level tail, e.g. an always present fan after the player stops.
            background.append(strength)
            if background.count > 20 { background.removeFirst() }
            if background.count == 20 {
                let sorted = background.sorted()
                if sorted[16] <= 500 && sorted[16] <= sorted[3] * 1.4 {
                    releaseGate = max(90, sorted[16] * 1.25)
                    calibrating = false
                }
            }
        }
        if strength > 0 { hasSignal = true }
        if strength < releaseGate {
            quietFrames += 1
            levels.append(strength)
            if levels.count > 60 { levels.removeFirst() }
        } else {
            quietFrames = 0
            levels.removeAll(keepingCapacity: true)
        }
        guard quietFrames >= endFrames || audio.count >= Self.blockSize else { return }
        // Bound a single turn even under sustained noise. A silence-only tail
        // closes the previous block without asking ASR to decode empty sound.
        let continues = quietFrames < endFrames && blocks < 2
        result.append(Segment(samples: hasSignal ? audio : [], continues: continues))
        audio = []
        hasSignal = false
        if continues {
            blocks += 1
        } else {
            blocks = 0
            quietFrames = 0
        }
    }

    static func wav(_ samples: [Int16]) -> Data {
        let length = UInt32(samples.count * 2)
        var data = Data(capacity: 44 + Int(length))
        func put<T: FixedWidthInteger>(_ value: T) {
            withUnsafeBytes(of: value.littleEndian) { data.append(contentsOf: $0) }
        }
        data.append(contentsOf: "RIFF".utf8)
        put(36 + length)
        data.append(contentsOf: "WAVEfmt ".utf8)
        put(UInt32(16))
        put(UInt16(1))
        put(UInt16(1))
        put(UInt32(rate))
        put(UInt32(rate * 2))
        put(UInt16(2))
        put(UInt16(16))
        data.append(contentsOf: "data".utf8)
        put(length)
        #if _endian(little)
        samples.withUnsafeBytes { data.append(contentsOf: $0) }
        #else
        for sample in samples { put(sample) }
        #endif
        return data
    }

    /// Only compare against output that overlapped this recording (including its
    /// short acoustic tail). This heuristic cannot replace acoustic cancellation.
    static func isEcho(_ heard: String, of reference: String) -> Bool {
        func normalize(_ text: String) -> String {
            String(text.prefix(1024)).folding(options: [.caseInsensitive, .widthInsensitive, .diacriticInsensitive],
                                               locale: Locale(identifier: "en_US_POSIX"))
                .filter { $0.isLetter || $0.isNumber }
        }
        let input = normalize(heard), output = normalize(reference)
        let n = input.count
        let latin = input.utf8.allSatisfy { $0 < 128 }
        guard !output.isEmpty else { return false }
        if input == output { return true }
        guard n >= (latin ? 5 : 3) else { return false }
        if ["怎么走", "在哪里", "找谁交", "还差几只", "下一步", "等等", "停一下", "再说一次"].contains(input) {
            return false
        }
        if output.contains(input) { return true }

        // Preserve short questions and deliberate interruptions even when most
        // of the rest repeats the answer verbatim.
        guard n >= (latin ? 10 : 6) else { return false }
        let changes = ["谁", "怎么", "几", "哪", "吗", "多少", "为什么", "什么", "等等",
                       "停一下", "别说", "不对", "再说", "重说", "who", "where", "when",
                       "how", "what", "why", "stop", "wait", "again"]
        if changes.contains(where: { input.contains($0) && !output.contains($0) }) { return false }

        if matches(Array(input), in: Array(output)) { return true }

        // SenseVoice often substitutes homophones in Mandarin names. Compare
        // syllables as units to avoid giving long syllables undue weight.
        guard !latin, n >= 8 else { return false }
        func syllables(_ text: String) -> [Substring] {
            let latin = text.applyingTransform(.mandarinToLatin, reverse: false) ?? text
            return latin.folding(options: .diacriticInsensitive, locale: nil).split(separator: " ")
        }
        let spoken = syllables(input)
        return spoken.count >= 8 && matches(spoken, in: syllables(output))
    }

    // Match the entire transcript against any contiguous excerpt. A local
    // match is necessary when capture starts halfway through playback.
    private static func matches<T: Equatable>(_ input: [T], in source: [T]) -> Bool {
        let tolerance = input.count / 5
        guard source.count >= input.count - tolerance else { return false }
        var previous = Array(repeating: 0, count: source.count + 1)
        var row = previous
        for (i, c) in input.enumerated() {
            row[0] = i + 1
            for j in source.indices {
                row[j + 1] = min(previous[j + 1] + 1, row[j] + 1, previous[j] + (source[j] == c ? 0 : 1))
            }
            swap(&row, &previous)
        }
        return previous.min()! <= tolerance
    }
}
