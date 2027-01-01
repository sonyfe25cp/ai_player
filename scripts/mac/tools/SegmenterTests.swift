import Foundation

// swiftc -parse-as-library VoiceSegmenter.swift tools/SegmenterTests.swift -o /tmp/test-segments
@main struct SegmenterTests {
    private static let size = 320

    private static func tone(_ frames: Int, _ peak: Double = 3000) -> [Int16] {
        let frame = (0..<size).map { Int16(peak * sin(2 * .pi * Double($0) / 80)) }
        return Array(repeating: frame, count: frames).flatMap { $0 }
    }

    private static func silence(_ frames: Int) -> [Int16] {
        Array(repeating: 0, count: frames * size)
    }

    static func main() throws {
        var fast = VoiceSegmenter(fast: true)
        let paused = tone(12) + silence(42) + tone(20)
        precondition(fast.ingest(silence(40) + paused + silence(44)).isEmpty)
        precondition(fast.ingest(silence(1)) == [silence(30) + paused + silence(45)])
        precondition(fast.ingest(tone(12,520) + silence(45)).count == 1)
        var custom = VoiceSegmenter(endpointMilliseconds: 1200)
        precondition(custom.ingest(tone(20) + silence(59)).isEmpty)
        precondition(custom.ingest(silence(1)) == [tone(20) + silence(60)])

        var detector = VoiceSegmenter()
        precondition(detector.ingest(silence(200)).isEmpty)
        precondition(!detector.speaking && detector.level == 0)
        var click = silence(10)
        click[1] = Int16.min
        click[size + 3] = Int16.max
        for _ in 0..<30 {
            precondition(detector.ingest(click).isEmpty)
        }
        precondition(!detector.speaking)
        precondition(detector.ingest(silence(40) + tone(40)).isEmpty)
        precondition(detector.speaking && detector.level > 0 && detector.level <= 1)
        precondition(detector.ingest(silence(49)).isEmpty)
        precondition(detector.speaking)
        let phrase = detector.ingest(silence(1))
        precondition(phrase.count == 1 && !detector.speaking && detector.seconds == 0)
        precondition(phrase == [silence(30) + tone(40) + silence(50)])
        let quietFollowUp = detector.ingest(tone(10, 520) + silence(50))
        precondition(quietFollowUp == [tone(10, 520) + silence(50)])

        var fan = VoiceSegmenter()
        precondition(fan.ingest(tone(600, 420)).isEmpty && !fan.speaking)
        precondition(fan.ingest(tone(24, 3000)).isEmpty)
        precondition(fan.ingest(tone(50, 420)).count == 1)
        var coldFan = VoiceSegmenter()
        precondition(coldFan.ingest(tone(30) + tone(80, 420)).count == 1 && !coldFan.speaking)
        var dc = VoiceSegmenter()
        precondition(dc.ingest([Int16](repeating: 4000, count: 16000)).isEmpty && !dc.speaking)
        let soft = (0..<55).flatMap {tone(1,[225.0,450,250,315,230,410,279][$0 % 7])}
        for utterance in [soft, soft + tone(16), soft.map { $0 + 4000 }, tone(6)] {
            var startup = VoiceSegmenter()
            precondition(startup.ingest(utterance + silence(50)) == [utterance + silence(50)])
        }
        var onset = VoiceSegmenter()
        let lowLead = tone(25, 105) + tone(16)
        let leadClip = onset.ingest(silence(50) + lowLead + silence(50))
        precondition(leadClip == [silence(5) + lowLead + silence(50)])

        var whole = VoiceSegmenter()
        let first = silence(38) + tone(10) + silence(35) + tone(20) + silence(85)
        let input = first + tone(14) + silence(54)
        let expected = whole.ingest(input)
        precondition(expected.count == 2)
        precondition(expected[0] == silence(30) + tone(10) + silence(35) + tone(20) + silence(50))
        precondition(expected[1] == silence(30) + tone(14) + silence(50))
        var packets = VoiceSegmenter()
        var chunks: [[Int16]] = []
        for start in stride(from: 0, to: input.count, by: 517) {
            chunks += packets.ingest(Array(input[start..<min(start + 517, input.count)]))
        }
        precondition(expected == chunks)

        for tail in [tone(4), tone(15, 420), tone(100)] {
            var long = VoiceSegmenter()
            let cap = long.ingestSegments(tone(1000))
            precondition(cap.count == 1 && cap[0].continues && long.speaking && long.seconds == 20)
            let final = long.ingestSegments(tail + silence(50))
            precondition(final.count == 1 && !final[0].continues && !long.speaking)
            precondition(cap[0].samples == tone(1000) && final[0].samples == tail + silence(50))
            precondition(long.ingest(silence(100)).isEmpty)
        }
        var atLimit = VoiceSegmenter()
        let ending = atLimit.ingestSegments(tone(990) + silence(50))
        precondition(ending.count == 2 && ending[0].continues && !ending[1].continues)
        precondition(ending[0].samples == tone(990) + silence(10) && ending[1].samples.isEmpty)
        precondition(!atLimit.speaking)
        var sustained = VoiceSegmenter()
        let bounded = sustained.ingestSegments(tone(3000))
        precondition(bounded.map(\.continues) == [true,true,false] && !sustained.speaking)
        precondition(bounded.flatMap(\.samples) == tone(3000))

        let bytes = VoiceSegmenter.wav([0, 1, -2, Int16.min, Int16.max])
        precondition(bytes.count == 54 && bytes[4] == 46 && bytes[40] == 10)
        precondition(bytes[24] == 0x80 && bytes[25] == 0x3e)
        precondition(Array(bytes.suffix(10)) == [0, 0, 1, 0, 254, 255, 0, 128, 255, 127])

        let ref = "追踪上是七比十，还差三只狗头人歹徒。补齐后回北郡找治安官玛克布莱德交任务就行。"
        let english = "Head back to Northshire to turn it in."
        precondition(VoiceSegmenter.isEcho("还差三只，狗头人！", of: ref))
        precondition(VoiceSegmenter.isEcho("找治安官马克布莱德交任务", of: ref))
        precondition(VoiceSegmenter.isEcho("追踪上市七比十还差三只狗头人歹徒不期后会被尽找治安官马克布莱的交任务救行", of: ref))
        precondition(VoiceSegmenter.isEcho("追踪烧是七比十还差三只狗头人歹徒补齐后回北郡找治安官马克布莱德交任务就行", of: ref))
        precondition(VoiceSegmenter.isEcho("追踪上士七比时还差三只狗头人歹徒不期后会被京找治安官马克布莱的交任务救信", of: ref))
        precondition(VoiceSegmenter.isEcho("HEAD BACK TO   Northshire...", of: english))
        precondition(VoiceSegmenter.isEcho("Ｈｅａｄ back to Northshire!", of: english))
        for text in ["", "对", "还差几只", "找谁交任务", "那个任务在哪里", "回北郡找治安官玛克布莱德交任务吗",
                     "回北郡找治安官玛克布莱德不对", "打断一下", "溪灯我想换个任务"] {
            precondition(!VoiceSegmenter.isEcho(text, of: ref))
        }
        precondition(!VoiceSegmenter.isEcho("How to get back to Northshire?", of: english))
        precondition(!VoiceSegmenter.isEcho("Head back to Northshire?", of: ""))
        print("Segmenter tests passed")
    }
}
