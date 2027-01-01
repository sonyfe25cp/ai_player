import AppKit
import Combine
import ImageIO
@preconcurrency import ScreenCaptureKit
import Vision

struct WindowChoice: Identifiable {
    let id: UInt32
    let title: String
    fileprivate let pid: pid_t
    fileprivate let isWoW: Bool

    fileprivate init?(_ window: SCWindow) {
        guard let app = window.owningApplication,
              app.processID != ProcessInfo.processInfo.processIdentifier,
              window.isOnScreen, window.windowLayer == 0, window.windowID != 0,
              window.frame.width > 0, window.frame.height > 0 else { return nil }
        id = window.windowID
        pid = app.processID
        let name = app.applicationName
        let caption = (window.title ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        isWoW = Self.isGame(app.bundleIdentifier, name: name)
        let owner = isWoW ? "魔兽世界" : name
        let label = caption.isEmpty || caption == name || caption == owner ? owner : "\(owner) · \(caption)"
        title = "#\(id)  " + String(label.prefix(42)) + (label.count > 42 ? "…" : "")
    }

    // A browser tab or editor title can also contain the game's name.
    static func isGame(_ bundle: String, name: String) -> Bool {
        let id = bundle.lowercased()
        if id == "com.blizzard.worldofwarcraft" {return true}
        guard id.isEmpty || id.hasPrefix("com.blizzard.worldofwarcraft.") else {return false}
        return ["魔兽世界", "魔獸世界", "world of warcraft", "worldofwarcraft", "wow"].contains(name.lowercased())
    }

    // Query metadata for this window only. Never substitute a screen or another window.
    fileprivate var isVisible: Bool {
        let info = CGWindowListCopyWindowInfo(.optionIncludingWindow, id) as? [[String: Any]]
        guard let row = info?.first else { return false }
        return row[kCGWindowOwnerPID as String] as? pid_t == pid
            && row[kCGWindowIsOnscreen as String] as? Bool == true
            && row[kCGWindowLayer as String] as? Int == 0
    }
}

// Serialize image decoding and Vision requests off the main actor.
private actor SceneReader {
    func read(_ url: URL) throws -> (CGImage, String) {
        try Task.checkCancellation()
        guard url.isFileURL else { throw CocoaError(.fileReadUnsupportedScheme) }
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: 4096
        ]
        guard let source = CGImageSourceCreateWithURL(url as CFURL, nil),
              let pixels = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary)
        else { throw CocoaError(.fileReadCorruptFile) }
        return (pixels, try recognize(pixels))
    }

    func recognize(_ pixels: CGImage) throws -> String {
        try Task.checkCancellation()
        let request = VNRecognizeTextRequest()
        request.recognitionLevel = .accurate
        request.recognitionLanguages = ["zh-Hans", "en-US"]
        request.minimumTextHeight = 0.003
        try VNImageRequestHandler(cgImage: pixels, options: [:]).perform([request])
        return (request.results ?? []).compactMap { $0.topCandidates(1).first?.string }
            .joined(separator: "\n")
    }
}

@MainActor
final class SceneCapture: ObservableObject {
    @Published private(set) var running = false
    @Published private(set) var busy = false
    @Published private(set) var status = "未读取画面"
    @Published private(set) var windows: [WindowChoice] = []
    @Published var selection: UInt32 = 0 {
        didSet {
            guard selection != oldValue else { return }
            stop()
            status = selection == 0 ? "请选择窗口" : "已选择窗口，等待开始"
        }
    }
    @Published private(set) var image: NSImage?
    @Published private(set) var text = ""
    @Published private(set) var updated: Date?
    @Published var interval: Double = 4

    private let reader = SceneReader()
    private var work: Task<Void, Never>?

    deinit { work?.cancel() }

    func stop() {
        work?.cancel()
        work = nil
        running = false
        busy = false
        image = nil
        text = ""
        updated = nil
        status = "已停止读取"
    }

    // Only the explicit refresh action may request screen-recording permission.
    func refresh() {
        stop()
        selection = 0
        windows = []
        guard CGPreflightScreenCaptureAccess() || CGRequestScreenCaptureAccess() else {
            status = "未获屏幕录制权限。授权并重新打开溪灯后，再刷新窗口。"
            return
        }
        busy = true
        status = "正在查找可见窗口…"
        work = Task { [weak self] in
            do {
                let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
                guard !Task.isCancelled, let self else { return }
                windows = content.windows.compactMap(WindowChoice.init).sorted {
                    if $0.isWoW != $1.isWoW { return $0.isWoW }
                    return $0.title.localizedStandardCompare($1.title) == .orderedAscending
                }
                let games = windows.filter(\.isWoW)
                if let game = games.first, games.count == 1 {
                    selection = game.id
                    status = "已找到魔兽世界，点「开始捕捉」后读取。"
                } else {
                    status = windows.isEmpty ? "未找到可见窗口，请打开游戏后刷新" :
                        (games.isEmpty ? "未找到魔兽世界，可选择窗口或重新刷新。" : "找到多个游戏窗口，请按编号选择。")
                }
                busy = false
            } catch {
                guard !Task.isCancelled else { return }
                self?.busy = false
                self?.status = "无法列出窗口，请检查屏幕录制权限后刷新"
            }
        }
    }

    func start() {
        stop()
        guard let target = windows.first(where: { $0.id == selection }) else {
            status = "请先刷新并选择窗口"
            return
        }
        running = true
        busy = true
        status = "正在读取所选窗口…"
        work = Task { [weak self, reader] in
            do {
                while !Task.isCancelled {
                    let started = ContinuousClock.now
                    self?.busy = true
                    let pixels = try await Self.capture(target)
                    try Task.checkCancellation()
                    let result = try await reader.recognize(pixels)
                    try Task.checkCancellation()
                    guard target.isVisible else { throw CocoaError(.fileNoSuchFile) }
                    self?.publish(pixels, result)
                    // A long OCR interval must not leave a closed window on display.
                    while let delay = self?.interval {
                        let remaining = Duration.seconds(max(1, delay)) - (ContinuousClock.now - started)
                        guard remaining > .zero else { break }
                        try await Task.sleep(for: min(.seconds(1), remaining))
                        guard target.isVisible else { throw CocoaError(.fileNoSuchFile) }
                    }
                }
            } catch {
                guard !Task.isCancelled, let self else { return }
                stop()
                selection = 0
                windows = []
                status = "窗口已不可见或读取失败，请检查权限并重新刷新窗口"
            }
        }
    }

    private static func capture(_ target: WindowChoice) async throws -> CGImage {
        guard CGPreflightScreenCaptureAccess() else { throw CocoaError(.fileReadNoPermission) }
        let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
        try Task.checkCancellation()
        guard let window = content.windows.first(where: {
            $0.windowID == target.id && $0.owningApplication?.processID == target.pid
        }), target.isVisible else { throw CocoaError(.fileNoSuchFile) }
        let filter = SCContentFilter(desktopIndependentWindow: window)
        let config = SCStreamConfiguration()
        let size = window.frame.size
        let scale = min(CGFloat(filter.pointPixelScale), 4096 / max(size.width, size.height))
        config.width = max(1, Int((size.width * scale).rounded()))
        config.height = max(1, Int((size.height * scale).rounded()))
        config.showsCursor = false
        config.ignoreShadowsSingleWindow = true
        if #available(macOS 14.2, *) { config.includeChildWindows = false }
        return try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: config)
    }

    func scanFile(_ url: URL) {
        stop()
        selection = 0
        busy = true
        status = "正在识别本机图片…"
        work = Task { [weak self, reader] in
            do {
                let (pixels, result) = try await reader.read(url)
                guard !Task.isCancelled else { return }
                self?.publish(pixels, result)
            } catch {
                guard !Task.isCancelled else { return }
                self?.busy = false
                self?.status = "无法读取图片，请选择有效的本机图片"
            }
        }
    }

    private func publish(_ pixels: CGImage, _ result: String) {
        image = NSImage(cgImage: pixels, size: .zero)
        text = result
        updated = Date()
        status = result.isEmpty ? "未识别到文字" : "本机文字识别完成"
        busy = false
    }
}
