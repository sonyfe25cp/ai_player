import SwiftUI
import AppKit
import AVFoundation
import Carbon.HIToolbox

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
        case thinking = "正在查找答案…", synthesizing = "正在准备播报…", playing = "正在播报"
    }

    static let manifest = Bundle.main.bundleURL.deletingLastPathComponent().appendingPathComponent("local-voices.json")
    static let backend = Bundle.main.bundleURL.appendingPathComponent("Contents/Resources/xideng")
    static let asr = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Models/Xideng-Jingjing/work/asr/transcribe")
    let voices: [Voice]
    @Published var voice: String {
        didSet {
            UserDefaults.standard.set(voice, forKey: "voice")
            if speaking { cancel() }
        }
    }
    @Published var pinned = UserDefaults.standard.object(forKey: "pinned") as? Bool ?? true {
        didSet {
            UserDefaults.standard.set(pinned, forKey: "pinned")
            window?.level = pinned ? .floating : .normal
        }
    }
    @Published var exchanges: [Exchange] = []
    @Published var pending = ""
    @Published var draft = ""
    @Published var error = ""
    @Published var hotkeyAvailable = false
    @Published var phase = Phase.ready {
        didSet { updateIcon?(phase == .recording) }
    }
    @Published var seconds = 20
    var speaking: Bool { phase == .synthesizing || phase == .playing }
    var canStart: Bool { phase == .ready || speaking }
    weak var window: NSWindow?
    var updateIcon: ((Bool) -> Void)?
    private var worker: Task<Void, Never>?
    private var recorder: AVAudioRecorder?
    private var recordingFile: URL?
    private var player: AVAudioPlayer?

    init() {
        let list = (try? JSONDecoder().decode([Voice].self, from: Data(contentsOf: Self.manifest))) ?? []
        voices = list
        let choice = UserDefaults.standard.string(forKey: "voice") ?? "jingjing-natural"
        voice = list.contains { $0.id == choice } ? choice : ""
    }

    func cancel() {
        worker?.cancel()
        worker = nil
        recorder?.stop()
        recorder = nil
        removeRecording()
        player?.stop()
        player = nil
        if draft.isEmpty { draft = pending }
        pending = ""
        phase = .ready
    }

    func clear() {
        cancel()
        exchanges.removeAll()
        draft = ""
        error = ""
    }

    // Only one operation owns the answer, recorder or player at any time.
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
            if !Task.isCancelled { self.cancel() }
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
        let history = exchanges.suffix(10).flatMap {
            [Turn(role: "user", content: $0.question), Turn(role: "assistant", content: $0.reply.answer)]
        }
        let request = Request(question: question, history: history, topic: exchanges.last?.reply.topic ?? "")
        let data = try await LocalCommand.run(Self.backend, ["ask"], input: JSONEncoder().encode(request))
        try Task.checkCancellation()
        let reply = try JSONDecoder().decode(Reply.self, from: data)
        guard !reply.answer.isEmpty else { throw ChatError("没有收到答案，请重试。") }
        pending = ""
        exchanges.append(Exchange(question: question, reply: reply))
        if !voice.isEmpty { try await play(reply.answer) }
    }

    func replay(_ text: String) {
        guard canStart, !voice.isEmpty else { return }
        start(.synthesizing) { try await self.play(text) }
    }

    private func play(_ text: String) async throws {
        phase = .synthesizing
        let wav = try await LocalCommand.run(Self.backend, ["speak", Self.manifest.path, voice], input: Data(text.utf8))
        try Task.checkCancellation()
        let audio = try AVAudioPlayer(data: wav)
        player = audio
        guard audio.play() else { throw ChatError("无法播放，请检查声音输出。") }
        phase = .playing
        while audio.isPlaying { try await Task.sleep(for: .milliseconds(120)) }
    }

    func toggleMic() {
        if phase == .recording {
            recorder?.stop()
            return
        }
        guard canStart else { return }
        start(.permission) {
            guard FileManager.default.isExecutableFile(atPath: Self.asr.path) else {
                throw ChatError("未找到本机转写工具，请用文字提问。")
            }
            guard AVCaptureDevice.default(for: .audio) != nil else {
                throw ChatError("没有检测到麦克风，请接入麦克风或用文字提问。")
            }
            let granted = await AVCaptureDevice.requestAccess(for: .audio)
            try Task.checkCancellation()
            guard granted else { throw ChatError("麦克风权限未开启，可以直接用文字提问。") }
            let text = try await self.transcribe()
            try Task.checkCancellation()
            try await self.ask(text)
        }
    }

    private func removeRecording() {
        if let recordingFile { try? FileManager.default.removeItem(at: recordingFile) }
        recordingFile = nil
    }

    private func transcribe() async throws -> String {
        let file = FileManager.default.temporaryDirectory.appendingPathComponent("xideng-\(UUID().uuidString).wav")
        recordingFile = file
        defer { if recordingFile == file { removeRecording() } }
        let mic = try AVAudioRecorder(url: file, settings: [
            AVFormatIDKey: kAudioFormatLinearPCM, AVSampleRateKey: 16000.0,
            AVNumberOfChannelsKey: 1, AVLinearPCMBitDepthKey: 16,
            AVLinearPCMIsFloatKey: false, AVLinearPCMIsBigEndianKey: false
        ])
        recorder = mic
        guard mic.record(forDuration: 20) else { throw ChatError("无法开始录音，请改用文字提问。") }
        seconds = 20
        phase = .recording
        while mic.isRecording {
            seconds = max(0, 20 - Int(mic.currentTime))
            try await Task.sleep(for: .milliseconds(100))
        }
        try Task.checkCancellation()
        recorder = nil
        phase = .transcribing
        let data = try await LocalCommand.run(Self.asr, [file.path])
        let fields = String(decoding: data, as: UTF8.self).split(separator: "\t", maxSplits: 1)
        guard fields.count == 2, fields[0] == file.lastPathComponent else { throw ChatError("未识别到问题，请再说一次。") }
        let text = fields[1].trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { throw ChatError("未识别到问题，请再说一次。") }
        return text
    }
}

struct ChatView: View {
    @ObservedObject var chat: Chat
    @FocusState private var focused: Bool
    private let accent = Color(red: 0.05, green: 0.49, blue: 0.46)
    private var recording: Bool { chat.phase == .recording }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 12) {
                Image(systemName: "waveform.circle.fill").font(.title).foregroundStyle(accent)
                Picker("播报音色", selection: $chat.voice) {
                    Text("仅文字").tag("")
                    ForEach(chat.voices) { voice in Text(voice.name).tag(voice.id) }
                }.labelsHidden().frame(maxWidth: 175).help("选择回答的播报音色")
                Spacer()
                Button { chat.pinned.toggle() } label: {
                    Image(systemName: chat.pinned ? "pin.fill" : "pin")
                        .foregroundStyle(chat.pinned ? accent : .secondary)
                }.help(chat.pinned ? "取消置顶" : "置顶显示")
                Button { chat.clear() } label: { Image(systemName: "trash") }.help("清空本次对话")
                Button { chat.window?.orderOut(nil) } label: { Image(systemName: "eye.slash") }.help("隐藏到菜单栏")
            }.buttonStyle(.plain).padding(12)
            Divider()
            transcript
            Divider()
            controls
        }
        .tint(accent)
        .background(.regularMaterial)
        .frame(minWidth: 365, minHeight: 330)
        .onAppear { focused = true }
    }

    private var transcript: some View {
        ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    if chat.exchanges.isEmpty && chat.pending.isEmpty {
                        VStack(alignment: .leading, spacing: 8) {
                            Label("要查哪个任务？", systemImage: "map").font(.headline)
                            Text("告诉我游戏版本、任务名和卡住的步骤。你也可以直接和我聊天。")
                                .foregroundStyle(.secondary).lineSpacing(3)
                            Text("我只听你主动录下的问题，不读取游戏画面。")
                                .font(.caption).foregroundStyle(.secondary)
                        }.padding(8)
                    }
                    ForEach(chat.exchanges) { entry in
                        question(entry.question)
                        VStack(alignment: .leading, spacing: 6) {
                            HStack {
                                Text("溪灯").font(.caption.bold()).foregroundStyle(.secondary)
                                if !chat.voice.isEmpty {
                                    Button { chat.replay(entry.reply.answer) } label: {
                                        Image(systemName: "speaker.wave.2")
                                    }.buttonStyle(.plain).disabled(!chat.canStart).help("用当前音色重播")
                                }
                            }
                            Text(entry.reply.answer).textSelection(.enabled).lineSpacing(3).fixedSize(horizontal: false, vertical: true)
                            if !entry.reply.source.isEmpty {
                                Label(entry.reply.source, systemImage: "book.closed").font(.caption)
                                    .foregroundStyle(.secondary).textSelection(.enabled)
                            }
                        }
                    }
                    if !chat.pending.isEmpty { question(chat.pending) }
                    Color.clear.frame(height: 1).id("bottom")
                }.frame(maxWidth: .infinity, alignment: .leading).padding(14)
            }
            .onChange(of: chat.pending) { proxy.scrollTo("bottom", anchor: .bottom) }
            .onChange(of: chat.exchanges.count) { proxy.scrollTo("bottom", anchor: .bottom) }
        }
    }

    private func question(_ text: String) -> some View {
        Text(text).textSelection(.enabled).padding(.vertical, 8).padding(.horizontal, 12)
            .background(accent.opacity(0.14), in: RoundedRectangle(cornerRadius: 12))
            .padding(.leading, 24).frame(maxWidth: .infinity, alignment: .trailing)
    }

    private var controls: some View {
        VStack(alignment: .leading, spacing: 9) {
            if !chat.error.isEmpty {
                Text(chat.error).font(.callout).foregroundStyle(.red).textSelection(.enabled).lineLimit(3)
            }
            if chat.voices.isEmpty {
                Text("未加载音色清单，当前仅文字回答。").font(.caption)
            }
            if !chat.hotkeyAvailable {
                Text("⌃⌥K 不可用，可能已被占用。请点麦克风录音。").font(.caption)
            }
            HStack {
                if recording {
                    Label("录音中 · 还剩 \(chat.seconds) 秒", systemImage: "record.circle.fill").foregroundStyle(.red)
                } else if chat.phase == .ready {
                    Text(chat.hotkeyAvailable ? "⌃⌥K 录音，再按一次发送 · 最长 20 秒" : "点麦克风录音，再点一次发送 · 最长 20 秒")
                        .foregroundStyle(.secondary)
                } else {
                    if chat.phase != .playing { ProgressView().controlSize(.small) }
                    Text(chat.phase.rawValue)
                }
                Spacer()
                if chat.phase != .ready {
                    Button(chat.speaking ? "停止播报" : "取消") { chat.cancel() }.controlSize(.small)
                }
            }.font(.caption).frame(minHeight: 20)
            HStack(spacing: 8) {
                Button { chat.toggleMic() } label: {
                    Image(systemName: recording ? "stop.circle.fill" : "mic.fill")
                        .foregroundStyle(recording ? Color.red : .primary)
                        .frame(width: 23, height: 28).font(.title3)
                }.buttonStyle(.plain).disabled(!chat.canStart && !recording)
                    .help(recording ? "结束录音并发送" : "开始录音")
                TextField("输入问题，按回车发送", text: $chat.draft)
                    .textFieldStyle(.roundedBorder).controlSize(.large)
                    .focused($focused).onSubmit { chat.submit() }
                Button { chat.submit() } label: {
                    Image(systemName: "arrow.up.circle.fill").font(.title).foregroundStyle(accent)
                }.buttonStyle(.plain).help("发送")
                    .disabled(!chat.canStart || chat.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }.padding(12)
    }
}

@main @MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    private let chat = Chat()
    private var window: NSWindow!
    private var status: NSStatusItem!
    private var hotKey: EventHotKeyRef?
    private var handler: EventHandlerRef?

    static func main() {
        let application = NSApplication.shared
        let delegate = AppDelegate()
        application.delegate = delegate
        application.setActivationPolicy(.regular)
        withExtendedLifetime(delegate) { application.run() }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let menu = NSMenu()
        let app = NSMenu()
        app.addItem(withTitle: "隐藏溪灯问答", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        app.addItem(withTitle: "退出溪灯问答", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        menu.addItem(withTitle: "", action: nil, keyEquivalent: "").submenu = app
        let edit = NSMenu(title: "编辑")
        for (title, action, key) in [("撤销", "undo:", "z"), ("剪切", "cut:", "x"), ("复制", "copy:", "c"),
                                      ("粘贴", "paste:", "v"), ("全选", "selectAll:", "a")] {
            edit.addItem(withTitle: title, action: Selector(action), keyEquivalent: key)
        }
        menu.addItem(withTitle: "", action: nil, keyEquivalent: "").submenu = edit
        NSApp.mainMenu = menu

        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 396, height: 510),
                          styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
        window.title = "溪灯问答"
        window.isReleasedWhenClosed = false
        window.delegate = self
        window.level = chat.pinned ? .floating : .normal
        window.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        window.contentView = NSHostingView(rootView: ChatView(chat: chat))
        window.contentMinSize = NSSize(width: 365, height: 330)
        window.center()
        window.setFrameAutosaveName("XidengChat")
        chat.window = window
        status = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        status.button?.target = self
        status.button?.action = #selector(toggleWindow)
        chat.updateIcon = { [weak self] recording in
            self?.status.button?.image = NSImage(systemSymbolName: recording ? "record.circle.fill" : "waveform.circle",
                                                   accessibilityDescription: recording ? "溪灯正在录音" : "显示或隐藏溪灯问答")
            self?.status.button?.contentTintColor = recording ? .systemRed : nil
        }
        chat.updateIcon?(false)
        chat.hotkeyAvailable = registerMicShortcut()
        showWindow()
    }

    private func registerMicShortcut() -> Bool {
        var type = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
        let id = EventHotKeyID(signature: 0x58444348, id: 1)
        let result = InstallEventHandler(GetApplicationEventTarget(), { _, event, context in
            guard let context, let event else { return OSStatus(eventNotHandledErr) }
            var key = EventHotKeyID()
            guard GetEventParameter(event, EventParamName(kEventParamDirectObject), EventParamType(typeEventHotKeyID),
                                    nil, MemoryLayout<EventHotKeyID>.size, nil, &key) == noErr,
                  key.signature == 0x58444348, key.id == 1 else { return OSStatus(eventNotHandledErr) }
            let app = Unmanaged<AppDelegate>.fromOpaque(context).takeUnretainedValue()
            Task { @MainActor in app.chat.toggleMic() }
            return noErr
        }, 1, &type, Unmanaged.passUnretained(self).toOpaque(), &handler)
        guard result == noErr else { return false }
        return RegisterEventHotKey(UInt32(kVK_ANSI_K), UInt32(controlKey | optionKey), id,
                                   GetApplicationEventTarget(), 0, &hotKey) == noErr
    }

    private func showWindow() {
        NSApp.unhide(nil)
        NSApp.activate()
        window.makeKeyAndOrderFront(nil)
    }

    @objc private func toggleWindow() {
        if window.isVisible && !NSApp.isHidden { window.orderOut(nil) } else { showWindow() }
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        sender.orderOut(nil)
        return false
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        showWindow()
        return false
    }

    func applicationWillTerminate(_ notification: Notification) {
        chat.cancel()
        if let hotKey { UnregisterEventHotKey(hotKey) }
        if let handler { RemoveEventHandler(handler) }
    }
}
