import SwiftUI
import AppKit
import Carbon.HIToolbox

// A borderless panel must explicitly opt in to keyboard focus for the composer.
private final class FloatingPanel: NSPanel {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }
}

@main @MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    private let chat = Chat()
    private var window: NSWindow!
    private var status: NSStatusItem!
    private var panel: NSPanel?
    private var hotKey: EventHotKeyRef?
    private var loopKey: EventHotKeyRef?
    private var handler: EventHandlerRef?
    private let voiceItem = NSMenuItem(title: "开启连续语音", action: #selector(toggleContinuous), keyEquivalent: "")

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
        app.addItem(withTitle: "隐藏溪灯", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        app.addItem(withTitle: "退出溪灯", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        menu.addItem(withTitle: "", action: nil, keyEquivalent: "").submenu = app
        let edit = NSMenu(title: "编辑")
        for (title, action, key) in [("撤销", "undo:", "z"), ("剪切", "cut:", "x"), ("复制", "copy:", "c"),
                                      ("粘贴", "paste:", "v"), ("全选", "selectAll:", "a")] {
            edit.addItem(withTitle: title, action: Selector(action), keyEquivalent: key)
        }
        menu.addItem(withTitle: "", action: nil, keyEquivalent: "").submenu = edit
        let windows = NSMenu(title: "窗口")
        windows.addItem(withTitle: "最小化", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        windows.addItem(withTitle: "缩放", action: #selector(NSWindow.performZoom(_:)), keyEquivalent: "")
        windows.addItem(withTitle: "关闭", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        menu.addItem(withTitle: "", action: nil, keyEquivalent: "").submenu = windows
        NSApp.mainMenu = menu
        NSApp.windowsMenu = windows

        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1110, height: 750),
                          styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
        window.title = "溪灯"
        window.appearance = NSAppearance(named: .darkAqua)
        window.isReleasedWhenClosed = false
        window.delegate = self
        window.level = chat.pinned ? .floating : .normal
        window.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        window.contentView = NSHostingView(rootView: MainView(chat: chat, prefs: chat.prefs, scene: chat.scene))
        window.contentMinSize = NSSize(width: 925, height: 615)
        window.center()
        window.setFrameAutosaveName("XidengMain")
        chat.window = window
        status = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        let controls = NSMenu()
        controls.addItem(withTitle: "显示或隐藏溪灯", action: #selector(toggleWindow), keyEquivalent: "").target = self
        controls.addItem(withTitle: "显示或隐藏桌面浮窗", action: #selector(togglePanel), keyEquivalent: "").target = self
        voiceItem.target = self
        controls.addItem(voiceItem)
        controls.addItem(.separator())
        controls.addItem(withTitle: "退出溪灯", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        status.menu = controls
        chat.setFloat = { [weak self] visible in self?.setPanel(visible) }
        chat.updateIcon = { [weak self] recording in
            guard let self else {return}
            self.voiceItem.title = self.chat.continuous ? "退出连续语音" : "开启连续语音"
            self.status.button?.image = NSImage(systemSymbolName: recording ? "record.circle.fill" : "waveform.circle",
                                                   accessibilityDescription: recording ? "溪灯正在录音" : "显示或隐藏溪灯")
            self.status.button?.contentTintColor = recording ? .systemRed : nil
        }
        chat.updateIcon?(false)
        chat.hotkeyAvailable = registerMicShortcut()
        chat.shortcut = chat.hotkeyAvailable ? "⌃⌥J" : ""
        showWindow()
        chat.prefs.test()
        chat.prepareSpeech()
    }

    func applicationDidBecomeActive(_ notification: Notification) {
        chat.refreshMic()
    }

    private func registerMicShortcut() -> Bool {
        var type = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
        let id = EventHotKeyID(signature: 0x58444D43, id: 1)
        let result = InstallEventHandler(GetApplicationEventTarget(), { _, event, context in
            guard let context, let event else { return OSStatus(eventNotHandledErr) }
            var key = EventHotKeyID()
            guard GetEventParameter(event, EventParamName(kEventParamDirectObject), EventParamType(typeEventHotKeyID),
                                    nil, MemoryLayout<EventHotKeyID>.size, nil, &key) == noErr,
                  key.signature == 0x58444D43, (key.id == 1 || key.id == 2) else { return OSStatus(eventNotHandledErr) }
            let app = Unmanaged<AppDelegate>.fromOpaque(context).takeUnretainedValue()
            let loop = key.id == 2
            Task { @MainActor in app.chat.toggleMic(loop:loop) }
            return noErr
        }, 1, &type, Unmanaged.passUnretained(self).toOpaque(), &handler)
        guard result == noErr else { return false }
        let loop = EventHotKeyID(signature:0x58444D43, id:2)
        if RegisterEventHotKey(UInt32(kVK_ANSI_L), UInt32(controlKey | optionKey), loop,
                               GetApplicationEventTarget(), 0, &loopKey) == noErr {
            chat.loopShortcut = "⌃⌥L"
        }
        return RegisterEventHotKey(UInt32(kVK_ANSI_J), UInt32(controlKey | optionKey), id,
                                   GetApplicationEventTarget(), 0, &hotKey) == noErr
    }

    private func showWindow() {
        NSApp.unhide(nil)
        NSApp.activate()
        if window.isMiniaturized { window.deminiaturize(nil) }
        window.makeKeyAndOrderFront(nil)
    }

    @objc private func toggleContinuous() { chat.toggleMic(loop:true) }

    @objc private func toggleWindow() {
        if window.isVisible && !window.isMiniaturized && !NSApp.isHidden {
            window.performClose(nil)
        } else { showWindow() }
    }

    @objc private func togglePanel() { setPanel(!chat.floating) }

    private func setPanel(_ visible: Bool) {
        if visible {
            if panel == nil {
                let view = NSHostingView(rootView: FloatView(chat: chat))
                view.wantsLayer = true
                view.layer?.cornerRadius = 16
                view.layer?.masksToBounds = true
                let size = NSSize(width: 390, height: 305)
                let frame = NSScreen.main?.visibleFrame ?? window.frame
                let rect = NSRect(x: frame.maxX - size.width - 24, y: frame.maxY - size.height - 24,
                                  width: size.width, height: size.height)
                let overlay = FloatingPanel(contentRect: rect, styleMask: [.borderless, .nonactivatingPanel, .resizable],
                                            backing: .buffered, defer: false)
                overlay.delegate = self
                overlay.appearance = NSAppearance(named: .darkAqua)
                overlay.backgroundColor = .clear
                overlay.isOpaque = false
                overlay.hasShadow = true
                overlay.isReleasedWhenClosed = false
                overlay.isMovableByWindowBackground = true
                overlay.hidesOnDeactivate = false
                overlay.level = .floating
                overlay.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
                overlay.contentView = view
                overlay.contentMinSize = NSSize(width: 360, height: 240)
                overlay.setFrameAutosaveName("XidengOverlay")
                panel = overlay
            }
            panel?.orderFrontRegardless()
        } else {
            stopListening()
            panel?.orderOut(nil)
            if !window.isVisible { chat.scene.stop() }
        }
        chat.floating = visible
    }

    private func stopListening() {
        if chat.continuous || chat.phase == .recording || chat.phase == .permission {
            chat.cancel()
        }
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        if sender === panel {
            setPanel(false)
        } else {
            stopListening()
            if !chat.floating { chat.scene.stop() }
            sender.orderOut(nil)
        }
        return false
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        showWindow()
        return false
    }

    func applicationWillTerminate(_ notification: Notification) {
        chat.cancel()
        chat.shutdownSpeech()
        chat.scene.stop()
        if let hotKey { UnregisterEventHotKey(hotKey) }
        if let loopKey { UnregisterEventHotKey(loopKey) }
        if let handler { RemoveEventHandler(handler) }
    }
}
