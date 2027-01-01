import SwiftUI
import AppKit
import AVFoundation

// Standalone test app with its own defaults. No live capture, microphone or playback.
@main @MainActor struct Smoke {
    static func main() async throws {
        let app = NSApplication.shared
        app.setActivationPolicy(.prohibited)
        let out = URL(fileURLWithPath:CommandLine.arguments[1],isDirectory:true)
        let chat = Chat()
        let prefs = chat.prefs
        let scene = chat.scene
        print("Input:",chat.microphone ?? "none")
        let roles = chat.voices.filter{!$0.id.hasPrefix("apple.")}
        precondition(roles.count == 9)
        chat.prefs.quickVoice = false
        chat.voice = ""
        chat.prefs.quickVoice = true
        prefs.test()
        let view = NSHostingView(rootView:MainView(chat:chat,prefs:prefs,scene:scene))
        let window = NSWindow(contentRect:NSRect(x:0,y:0,width:1110,height:750),styleMask:[.titled,.resizable],backing:.buffered,defer:false)
        window.appearance = NSAppearance(named:.darkAqua)
        window.contentView = view
        chat.shortcut = "⌃⌥J"
        chat.loopShortcut = "⌃⌥L"
        chat.hotkeyAvailable = true
        func snap(_ name:String) async throws {
            try await Task.sleep(for:.milliseconds(150))
            window.layoutIfNeeded()
            view.layoutSubtreeIfNeeded()
            let rep = view.bitmapImageRepForCachingDisplay(in:view.bounds)!
            view.cacheDisplay(in:view.bounds,to:rep)
            try rep.representation(using:.png,properties:[:])!.write(to:out.appendingPathComponent(name + ".png"))
        }
        try await snap("home")
        for page in SettingsPage.allCases {
            chat.settings=page
            try await snap(page.rawValue)
        }
        precondition(WindowChoice.isGame("com.blizzard.worldofwarcraft", name:"Wow"))
        precondition(!WindowChoice.isGame("com.apple.Safari",name:"魔兽世界"))
        precondition(!WindowChoice.isGame("com.microsoft.VSCode",name:"wow"))
        chat.settings = .study
        try await Task.sleep(for:.milliseconds(200))
        let study = chat.study
        await study.load()
        precondition(study.profiles.count == 9 && study.scenarios.count == 3 && study.error.isEmpty)
        for scenario in ["quest","farming","battleground"] {
            await study.replayExample(scenario)
            precondition(study.report?.observedOutcomes == 1 && study.report?.inputDispatch == false && study.error.isEmpty)
        }
        try await snap("review")
        print("Study and game identification passed")
        chat.settings=nil
        while prefs.checking {try await Task.sleep(for:.milliseconds(100))}
        print("Model:",prefs.probeStatus,prefs.model)
        precondition(prefs.reachable)
        let size = NSSize(width:1024,height:460)
        let image = NSImage(size:size)
        image.lockFocus()
        NSColor.black.setFill()
        NSRect(origin:.zero,size:size).fill()
        for (index,text) in ["任务追踪","剿灭狗头人","狗头人歹徒  7/10"].enumerated() {
            (text as NSString).draw(at:NSPoint(x:66,y:320-index*108),withAttributes:[.font:NSFont.systemFont(ofSize:47),.foregroundColor:NSColor.white])
        }
        image.unlockFocus()
        let file=out.appendingPathComponent("quest.png")
        try NSBitmapImageRep(data:image.tiffRepresentation!)!.representation(using:.png,properties:[:])!.write(to:file)
        scene.scanFile(file)
        while scene.busy { try await Task.sleep(for:.milliseconds(100)) }
        print("OCR:",scene.text)
        precondition(scene.text.contains("狗头人"))
        chat.library.look("剿灭狗头人")
        chat.draft="这个任务还差几只？"
        chat.submit()
        while chat.phase != .ready { try await Task.sleep(for:.milliseconds(100)) }
        print("Matches:",chat.library.items.count,"Error:",chat.error)
        precondition(!chat.library.items.isEmpty && chat.exchanges.count == 1)
        let first=chat.exchanges[0].reply
        print("Answer:",first.answer,first.source,first.topic)
        precondition(first.topic == "quest:7")
        try await snap("reply")
        scene.stop()
        precondition(scene.image == nil && scene.text.isEmpty)
        chat.draft="最后找谁交？"
        chat.submit()
        while chat.phase != .ready { try await Task.sleep(for:.milliseconds(100)) }
        print("Follow-up:",chat.exchanges.last!.reply.answer,chat.error)
        precondition(chat.exchanges.count == 2 && chat.exchanges[1].reply.topic == "quest:7")
        chat.prefs.quickVoice = false
        for id in ["jingjing-natural","ganyu-normal"] {
            guard let role=roles.first(where:{$0.id == id}) ?? roles.first(where:{$0.id.hasPrefix("ganyu-")}) else {fatalError()}
            chat.voice=role.id
            let bytes=try await LocalCommand.run(Chat.backend,["speak",Chat.manifest.path,chat.voice],input:Data(first.answer.utf8))
            let wav = out.appendingPathComponent(chat.voice + ".wav")
            try bytes.write(to:wav)
            let player=try AVAudioPlayer(data:bytes)
            print("Audio:",role.name,player.duration)
            precondition(player.duration > 0.4)
            let speech=try await LocalCommand.run(Chat.asr,[wav.path])
            print("Transcribed:",String(decoding:speech,as:UTF8.self))
        }
        chat.clear()
        chat.shutdownSpeech()
        chat.prefs.quickVoice = true
        precondition(chat.exchanges.isEmpty && chat.phase == .ready)
        print("PASS")
    }
}
