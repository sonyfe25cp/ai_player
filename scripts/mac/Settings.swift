import SwiftUI

// Avoid expansion of the preview macro in a command-line Swift build.
typealias ViewState<T> = SwiftUI.State<T>

struct SettingsView: View {
    @ObservedObject var chat: Chat
    @ObservedObject var prefs: Preferences
    @ObservedObject var scene: SceneCapture
    let page: SettingsPage
    @ViewState private var draft = ""
    var body: some View {
        HStack(spacing:0) {
            VStack(alignment:.leading,spacing:6) {
                Text("设置").font(.title2.bold()).padding(.leading,12).padding(.bottom,9)
                ForEach(SettingsPage.allCases) { p in
                    Button { chat.settings=p } label: {
                        HStack(spacing:10) {
                            Image(systemName:p.icon).frame(width:22)
                            Text(p.rawValue)
                            Spacer()
                        }
                        .padding(.horizontal,12).frame(height:38)
                        .foregroundStyle(page == p ? Color.gold : Color.ink)
                        .background(page == p ? Color.gold.opacity(0.12) : .clear,in:RoundedRectangle(cornerRadius:9))
                        .contentShape(Rectangle())
                    }.buttonStyle(.plain)
                }
                Spacer()
                VStack(alignment:.leading,spacing:4) {
                    Text("溪灯  ·  macOS  " + (Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? ""))
                    if let commit = Bundle.main.infoDictionary?["XidengRevision"] as? String {
                        Text("M1–M6  ·  " + String(commit.prefix(7))).monospaced()
                    }
                }.note().padding(.leading,12)
            }.padding(17).frame(width:205).background(Color.rail)
            Divider()
            ScrollView {
                VStack(alignment:.leading,spacing:18) {
                    Text(page.rawValue).font(.system(size:22,weight:.semibold))
                    switch page {
                    case .model: model
                    case .mic: mic
                    case .voice: voice
                    case .game: game
                    case .study: StudyView(study:chat.study)
                    case .skills: skills
                    case .knowledge: knowledge
                    case .control: control
                    case .appearance: appearance
                    }
                }.padding(28).frame(maxWidth:840,alignment:.leading)
            }.id(page).frame(maxWidth:.infinity)
        }.buttonStyle(KeyButton()).toggleStyle(.switch)
    }

    private func section<Content:View>(_ title:String,_ icon:String, @ViewBuilder content: ()->Content) -> some View {
        VStack(alignment:.leading,spacing:14) {
            Head(title,icon)
            content()
        }.frame(maxWidth:.infinity,alignment:.leading).panel(19)
    }
    @ViewBuilder private var model: some View {
        section("本机问答服务","cpu") {
            HStack {
                Text("127.0.0.1")
                TextField("端口",text:$prefs.port).frame(width:80)
                Text("/v1")
                Spacer()
                Status(text:prefs.probeStatus,good:prefs.reachable)
            }
            HStack {
                Text("模型名称")
                TextField("模型 ID",text:$prefs.model).onSubmit{prefs.test()}
                if !prefs.models.isEmpty {
                    Menu("选择模型") {
                        ForEach(prefs.models,id:\.self){ id in
                            Button(id){prefs.model=id;prefs.test()}
                        }
                    }.fixedSize()
                }
            }
            HStack {
                Button("检测连接"){prefs.test()}.buttonStyle(KeyButton(primary:true)).disabled(prefs.checking)
                Button("恢复默认"){prefs.port="8017";prefs.model="qwen4-splash";prefs.test()}
            }
            Text("使用本机兼容 OpenAI 的接口。模型离线时，仍可查询已收录的游戏资料。").note()
        }
        section("回答方式","bubble.left.and.bubble.right") {
            Toggle("需要时分步骤讲解",isOn:$prefs.detail)
            Text("默认给出一两句短答，方便战斗中听清。角色语音优先播报开头的短句，完整回复留在对话里。").note()
        }
    }

    @ViewBuilder private var mic: some View {
        section("系统默认输入","mic") {
            HStack {
                Status(text:chat.microphone ?? "未检测到麦克风",good:chat.microphone != nil)
                Spacer()
                Button("声音设置"){
                    if let url = URL(string:"x-apple.systempreferences:com.apple.Sound-Settings.extension") {
                        NSWorkspace.shared.open(url)
                    }
                }
                Button("重新检测"){chat.refreshMic()}
            }
            ProgressView(value:Double(chat.meter)).tint(.fresh)
            HStack {
                if chat.phase == .ready {
                    Button("测试麦克风 · 3 秒"){chat.toggleMic(test:true)}.buttonStyle(KeyButton(primary:true))
                } else {
                    Button("停止"){chat.cancel()}
                    Text(chat.phase == .recording ? "说句话试试 · 还剩 \(chat.seconds) 秒" : chat.phase.rawValue)
                }
                if !chat.micReport.isEmpty {Text(chat.micReport).note()}
            }
            if !chat.error.isEmpty { Text(chat.error).foregroundStyle(Color.coral) }
            Text("测试只检查音量，不发送问题。要更换设备，请打开系统设置 → 声音 → 输入。首次录音需允许溪灯使用麦克风。").note()
        }
        section("游戏中提问","waveform") {
            Status(text:chat.hotkeyAvailable ? "全局快捷键  ⌃⌥J  ·  Control + Option + J" : "快捷键不可用，请点「按一下说话」",good:chat.hotkeyAvailable)
            Text("按一次开始说话，再按一次发送。单次最长 20 秒。录音在本机转写，完成后删除。").note()
        }
        section("连续语音","waveform.circle") {
            Toggle("快速响应",isOn:$prefs.quickVoice)
                .disabled(chat.continuous || chat.phase != .ready)
                .onChange(of:prefs.quickVoice) {
                    if prefs.quickVoice {chat.prepareSpeech()} else {chat.shutdownSpeech()}
                }
            Text(prefs.quickVoice ? "停顿约 0.9 秒发送。预加载角色语音，适当缓冲后播放。长问题分段转写，合并后提问。" : "停顿约 1 秒发送。角色语音合成完整后再播放。").note()
            HStack {
                Toggle("允许插话",isOn:$prefs.allowInterruption).disabled(chat.continuous || chat.phase == .permission)
                Spacer()
                Button(chat.continuous ? "退出连续语音" : "开启连续语音") {chat.toggleMic(loop:true)}
                    .buttonStyle(KeyButton(primary:!chat.continuous)).disabled(!chat.continuous && !chat.canStart)
            }
            if !chat.loopShortcut.isEmpty {
                Text("⌃⌥L  ·  Control + Option + L　全局开启或退出连续语音").foregroundStyle(Color.gold)
            }
            Text(prefs.allowInterruption ? "转写、思考和播报时持续收音，确认新问题后中断旧播报。请戴耳机，避免误收外放的声音。" : "轮流对话时保持麦克风连接，以免蓝牙耳机反复切换。回答期间丢弃输入，播完再听下一句。").note()
            Text("切回游戏或最小化窗口后，收音仍会继续。说「退出连续语音」或点击退出即可停听。麦克风启用时菜单栏图标为红色。").note()
        }
    }

    @ViewBuilder private var voice: some View {
        section("语音包","speaker.wave.2") {
            HStack {
                VoiceMenu(chat:chat)
                Spacer()
                if chat.speaking {
                    Button("停止试听"){chat.cancel()}
                } else {
                    Button("试听"){chat.previewVoice()}
                        .buttonStyle(KeyButton(primary:true)).disabled(chat.voice.isEmpty || !chat.canStart)
                }
            }
            HStack {
                Text("播报音量")
                Slider(value:$prefs.volume,in:0...1)
                Text("\(Int((prefs.volume*100).rounded()))%").monospacedDigit().frame(width:48)
            }
            if !chat.error.isEmpty {Text(chat.error).foregroundStyle(Color.coral)}
            Toggle("完整合成后播放",isOn:$prefs.completePlayback).disabled(!prefs.quickVoice)
            Text("如果游戏繁忙时声音仍有停顿，可开启此选项。角色会等整段语音准备好后再开口，首句等待时间更长。").note()
            Text("「仅文字」会关闭自动播报，仍可用麦克风提问。音量从下一次播放开始生效。").note()
        }
        section("本机声音","person.wave.2") {
            Text("鲸鱼娘 · 六种情绪　／　甘雨 · 三种语速")
            Text("两组角色声音仅供个人非商业体验，使用萌音nya 的 jingjing-voice 和 zomehwh 的 VITS 模型。首次生成可能需要稍等。").note()
            Text("Mac 系统声音按本机安装情况列出中文、英语、日语和韩语音色。选择外语声音时，会请模型用对应语言回答。").note()
        }
    }

    @ViewBuilder private var game: some View {
        section("单窗口捕捉","macwindow") {
            CaptureControls(chat:chat,scene:scene)
            HStack {
                Text("读取间隔")
                Slider(value:$scene.interval,in:2...10,step:1)
                Text("\(Int(scene.interval)) 秒").monospacedDigit()
            }
            Text("刷新窗口时可能需要在系统设置 → 隐私与安全性中允许屏幕录制。授权后如有提示，请退出并重新打开溪灯。也可以直接导入截图。").note()
        }
        section("文字识别","text.viewfinder") {
            Toggle("提问时附上识别文字",isOn:$chat.useScene)
            Text("本机识别中英文。每次最多附上 1800 字，窗口中可见的聊天信息也可能被识别。停止捕捉会清除当前画面和识别结果。").note()
            if scene.text.isEmpty { Text("暂无识别文字").note() }
            else { Text(scene.text).textSelection(.enabled).lineSpacing(4) }
        }
    }

    @ViewBuilder private var control: some View {
        section("只读陪伴","eye") {
            Text("溪灯只读取你选中的窗口，帮你看任务、查资料和回答问题。移动、战斗和交任务都由你操作。")
            Toggle("提问时附上识别文字",isOn:$chat.useScene)
            Button("选择游戏窗口"){chat.settings = .game}
        }
        section("操作快捷键","keyboard") {
            if chat.hotkeyAvailable { Text("⌃⌥J　开始或结束一次提问，连续语音中按下可退出") }
            if !chat.loopShortcut.isEmpty {Text("⌃⌥L　开启或退出连续语音")}
            Text("⌘,　切换设置和对话")
            Text("Esc　返回对话，或取消正在进行的提问与播报")
            Text("⌘Q　退出溪灯，关闭浮窗并停止捕捉")
        }
    }
    private var cleaned:String {draft.trimmingCharacters(in:.whitespacesAndNewlines)}
    @ViewBuilder private var skills: some View {
        section("常用提问","bolt") {
            Text("在对话首页保留最多三个常用问题。点击问题可放入输入框，编辑后再发送。").note()
            ForEach(prefs.quick) { item in
                HStack {
                    Button(item.text){chat.fill(item.text)}
                    Spacer()
                    Button("移除"){prefs.quick.removeAll{$0.id == item.id}}
                }
            }
            HStack {
                TextField("新问题，最多 20 字",text:$draft)
                Button("添加"){
                    prefs.quick.append(QuickQuestion(text:cleaned));draft=""
                }.disabled(cleaned.isEmpty || cleaned.count > 20 || prefs.quick.count >= 3)
                Button("恢复默认"){prefs.quick=Preferences.initial}
            }
            Text("Mac 版支持快捷提问，本页不加载外部脚本。").note()
        }
    }

    @ViewBuilder private var knowledge: some View {
        section("对话偏好","text.bubble") {
            Toggle("回答时参考本次对话最近五轮",isOn:$prefs.remember)
            TextField("例如，我玩联盟法师，告诉我路线时带上地名",text:$prefs.preference)
                .onChange(of:prefs.preference) { if prefs.preference.count > 240 {prefs.preference=String(prefs.preference.prefix(240))} }
            Text("偏好最多 240 字，保存在本机。对话在退出时清除。").note()
        }
        section("魔兽世界 · 无限服","books.vertical") {
            Text("内置资料只覆盖部分任务和区域。遇到未收录的任务，可打开任务日志并结合画面提问。").note()
            LibraryView(chat:chat,lib:chat.library)
        }
    }
    @ViewBuilder private var appearance: some View {
        section("旅伴形象","paintpalette") {
            HStack {
                Lamp(size:80,ice:prefs.ice)
                Picker("配色",selection:$prefs.ice) {
                    Text("苔金旅人").tag(false)
                    Text("冰蓝旅人").tag(true)
                }.pickerStyle(.segmented).frame(maxWidth:320)
            }
        }
        section("窗口","macwindow.on.rectangle") {
            Toggle("主窗口置顶",isOn:$chat.pinned)
            Button(chat.floating ? "收起浮窗" : "显示桌面浮窗"){chat.setFloat?(!chat.floating)}
            Text("浮窗与主窗口共享对话和语音包。可以拖动边缘调整大小，点击菜单栏的波形图标可重新显示主窗口。").note()
        }
    }
}
