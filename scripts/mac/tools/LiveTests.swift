import SwiftUI
import AppKit

// No live mic, no audio device playback. Drive the real streaming gate with
// local test audio and a temporary question backend under the smoke bundle.
@main @MainActor struct LiveTests {
    static func wait(_ condition: () -> Bool) async throws {
        for _ in 0..<600 {
            if condition() {return}
            try await Task.sleep(for:.milliseconds(25))
        }
        throw ChatError("等待测试状态超时。")
    }

    static func feed(_ data: [Int16], into session: LiveConversation) {
        let sequence = Array(repeating:Int16(0),count:6400) + data + Array(repeating:0,count:17_600)
        for start in stride(from:0,to:sequence.count,by:1597) {
            session.receive(Array(sequence[start..<min(start+1597,sequence.count)]))
        }
    }

    static func main() async throws {
        NSApplication.shared.setActivationPolicy(.prohibited)
        let out = URL(fileURLWithPath:CommandLine.arguments[1],isDirectory:true)
        let chat = Chat()
        chat.prefs.allowInterruption = true
        chat.shortcut = "⌃⌥J"
        chat.loopShortcut = "⌃⌥L"
        chat.hotkeyAvailable = true
        chat.voice = ""
        var recording = false
        chat.updateIcon = {recording = $0}
        let view = NSHostingView(rootView:MainView(chat:chat,prefs:chat.prefs,scene:chat.scene))
        let window = NSWindow(contentRect:NSRect(x:0,y:0,width:1110,height:750),styleMask:[.titled,.resizable],backing:.buffered,defer:false)
        window.appearance = NSAppearance(named:.darkAqua)
        window.contentView = view
        func snap(_ name:String) async throws {
            try await Task.sleep(for:.milliseconds(150))
            window.layoutIfNeeded()
            view.layoutSubtreeIfNeeded()
            let rep = view.bitmapImageRepForCachingDisplay(in:view.bounds)!
            view.cacheDisplay(in:view.bounds,to:rep)
            try rep.representation(using:.png,properties:[:])!.write(to:out.appendingPathComponent(name+".png"))
        }
        try await snap("home")
        chat.settings = .mic
        try await snap("mic")
        chat.settings = nil
        let tone = (0..<9000).map { Int16(3200 * sin(Double($0) * .pi / 40)) }
        var heard: [String] = []
        var turn = 0
        let session = LiveConversation { _ in
            turn += 1
            try await Task.sleep(for:.milliseconds(40))
            return ["第一句","","第二句"][turn - 1]
        }
        session.onText = {heard.append($0)}
        for _ in 0..<3 {feed(tone,into:session)}
        try await wait {heard.count == 2}
        precondition(heard == ["第一句","第二句"])
        session.stop()
        let late = LiveConversation { _ in
            try? await Task.sleep(for:.milliseconds(100))
            return "不该提交"
        }
        late.onText = {heard.append($0)}
        feed(tone,into:late)
        try await Task.sleep(for:.milliseconds(30))
        late.stop()
        feed(tone,into:late)
        try await Task.sleep(for:.milliseconds(120))
        precondition(heard.count == 2)
        print("PASS serial decode, silent clip, stopped session")
        var blocks: [Int] = []
        var longQuestions: [String] = []
        let long = LiveConversation { audio in
            blocks.append(audio.count)
            return blocks.count == 1 ? "帮我查一下" : "这个任务"
        }
        long.onText = { longQuestions.append($0) }
        let frame = Array(tone.prefix(320))
        long.receive(Array(repeating:frame,count:1000).flatMap{$0})
        try await Task.sleep(for:.milliseconds(50))
        precondition(blocks.isEmpty && longQuestions.isEmpty)
        long.receive(tone + Array(repeating:0,count:17_600))
        try await wait {longQuestions.count == 1}
        precondition(blocks.count == 2 && longQuestions == ["帮我查一下这个任务"])
        long.stop()
        print("PASS no partial question at 20 s; assembled one question from both blocks")
        chat.prefs.quickVoice = false
        chat.prefs.allowInterruption = false
        chat.voice = "jingjing-natural"
        var plainTurns = 0
        let ordinary = LiveConversation { _ in
            plainTurns += 1
            return "我想问第" + String(plainTurns) + "个问题"
        }
        chat.attachLive(ordinary)
        precondition(!chat.canInterrupt && recording && chat.continuous)
        feed(tone,into:ordinary)
        try await wait {chat.phase == .thinking}
        feed(tone,into:ordinary)
        try await wait {chat.phase == .synthesizing}
        feed(tone,into:ordinary)
        chat.voice = "ganyu-normal"
        try await wait {chat.phase == .listening}
        precondition(chat.voice == "ganyu-normal" && chat.continuous && chat.error.isEmpty && plainTurns == 1)
        feed(tone,into:ordinary)
        try await wait {chat.phase == .listening && chat.exchanges.count == 2}
        precondition(plainTurns == 2 && chat.error.contains("test voice unavailable") && recording)
        chat.voice = ""
        feed(tone,into:ordinary)
        try await wait {chat.phase == .listening && plainTurns == 3 && chat.exchanges.count == 3}
        precondition(chat.continuous && recording)
        chat.clear()
        precondition(!recording)
        chat.prefs.quickVoice = true
        chat.prefs.allowInterruption = true
        print("PASS turn-taking mic keeps route, discards during answers, resumes on switch and synthesis error")
        let overlapping = LiveConversation()
        chat.attachLive(overlapping)
        precondition(chat.canInterrupt && recording)
        overlapping.onText?("剿灭狗头人怎么做")
        try await Task.sleep(for:.milliseconds(60))
        overlapping.onText?("我已经打了七只")
        try await wait {chat.exchanges.count == 1 && chat.phase == .listening}
        precondition(chat.exchanges[0].question == "剿灭狗头人怎么做。我已经打了七只")
        precondition(chat.continuous && recording)
        chat.toggleMic(loop:true)
        precondition(!recording && !chat.continuous)
        print("PASS interruption while thinking, retained context, keyboard stop")
        chat.clear()
        let live = LiveConversation()
        live.setFastEndpoint(true)
        chat.attachLive(live)
        let sample = "追踪上是七比十，还差三只狗头人歹徒。补齐后回北郡找治安官玛克布莱德交任务就行。"
        chat.phase = .playing
        live.beganPlaying(sample)
        try await snap("live")
        if CommandLine.arguments.count > 2 {
            let dir = URL(fileURLWithPath:CommandLine.arguments[2],isDirectory:true)
            func fixture(_ name: String) throws -> [Int16] {
                let file = try Data(contentsOf:dir.appendingPathComponent(name+".wav"))
                precondition(file.count > 44 && file[44-8..<44-4] == Data("data".utf8))
                return file.dropFirst(44).withUnsafeBytes {Array($0.bindMemory(to:Int16.self))}
            }
            feed(try fixture("answer"),into:live)
            feed(try fixture("follow"),into:live)
            try await wait { chat.exchanges.count >= 1 && chat.phase == .listening }
            precondition(chat.exchanges.count == 1 && chat.exchanges[0].question.contains("找谁交"))
            print("PASS rejected playback echo, accepted real ASR follow-up",chat.exchanges[0].question)
            feed(try fixture("question"),into:live)
            try await wait {chat.exchanges.count == 2}
            precondition(chat.exchanges.last!.question.contains("狗头人"))
            feed(try fixture("stop"),into:live)
            try await wait {!chat.continuous}
            precondition(!recording && chat.phase == .ready && chat.exchanges.count == 2)
            print("PASS ASR round two, voice stop, icon reset")
        }
        chat.cancel()
        chat.clear()
        let broken = LiveConversation { _ in throw ChatError("本机转写失败") }
        chat.attachLive(broken)
        feed(tone,into:broken)
        try await wait {!chat.continuous}
        precondition(!recording && chat.phase == .ready && chat.error == "本机转写失败")
        print("PASS error shutdown")
        chat.shutdownSpeech()
    }
}
