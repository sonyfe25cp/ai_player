import SwiftUI

struct Conversation:View {
    @ObservedObject var chat:Chat
    @ObservedObject var prefs:Preferences
    @ObservedObject var scene:SceneCapture
    @ViewState private var clearing=false
    var body:some View {
        VStack(alignment:.leading,spacing:14) {
            HStack(spacing:14) {
                Head("对话","bubble.left.and.bubble.right")
                Button{chat.settings = .model} label:{
                    Status(text:prefs.model.isEmpty ? "设置模型" : prefs.model,good:prefs.reachable)
                }.buttonStyle(.plain).help(prefs.probeStatus)
                Spacer()
                VoiceMenu(chat:chat)
                Button {clearing=true} label: { Image(systemName:"trash").foregroundStyle(Color.mild) }
                    .buttonStyle(.plain).help("清空对话").disabled(chat.exchanges.isEmpty || !chat.canStart)
                    .confirmationDialog("清空本次对话？",isPresented:$clearing) {
                        Button("清空对话",role:.destructive){chat.clear()}
                        Button("取消",role:.cancel){}
                    }
            }.frame(height:28)
            Divider()
            if chat.exchanges.isEmpty && chat.pending.isEmpty {
                VStack(spacing:14) {
                    Spacer()
                    Lamp(size:112,ice:prefs.ice,active:chat.phase != .ready)
                    Text("今天想聊点什么？").font(.system(size:23,weight:.semibold))
                    Text(scene.image == nil ? "直接提问，或在左侧开始捕捉，让我看看游戏画面。" : "打开任务日志或选中目标，问我下一步怎么做。").foregroundStyle(Color.mild).font(.system(size:14))
                    HStack(spacing:10) {
                        if scene.image != nil {
                            chip("我现在在哪里？")
                            chip("这个任务怎么做？")
                        } else {
                            ForEach(prefs.quick.prefix(3)) { entry in chip(entry.text) }
                        }
                    }.padding(.top,6)
                    Spacer()
                    Spacer().frame(height:18)
                }.frame(maxWidth:.infinity)
            } else {
                Transcript(chat:chat)
            }
            if scene.image != nil {
                HStack {
                    Toggle("提问时附上识别文字",isOn:$chat.useScene)
                    Spacer()
                    Text(scene.text.isEmpty ? "没有可用文字" : "已识别 \(scene.text.count) 字").note()
                    Button("核对"){chat.settings = .game}.buttonStyle(.plain).foregroundStyle(Color.gold)
                }
            }
            Composer(chat:chat)
        }.padding(21)
    }
    private func chip(_ text:String) -> some View {
        Button{chat.fill(text)} label: {
            Text(text).lineLimit(1).padding(.horizontal,14).frame(height:34)
                .background(Color.panel,in:Capsule()).overlay(Capsule().stroke(Color.line))
        }.buttonStyle(.plain).help(text)
    }
}

struct Transcript: View {
    @ObservedObject var chat: Chat
    var body:some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment:.leading,spacing:20) {
                    ForEach(chat.exchanges) { exchange in
                        question(exchange.question)
                        HStack(alignment:.top,spacing:9) {
                            Lamp(size:36,ice:chat.prefs.ice)
                            VStack(alignment:.leading,spacing:8) {
                                HStack {
                                    Text("溪灯").font(.system(size:13,weight:.bold)).foregroundStyle(Color.gold)
                                    if !chat.voice.isEmpty {
                                        Button{chat.replay(exchange.reply.answer)} label:{ Image(systemName:"speaker.wave.2") }
                                            .buttonStyle(.plain).help("用所选音色重播").disabled(!chat.canStart)
                                    }
                                    Button {
                                        NSPasteboard.general.clearContents()
                                        NSPasteboard.general.setString(exchange.reply.answer,forType:.string)
                                    } label: { Image(systemName:"doc.on.doc") }.buttonStyle(.plain).help("复制回答")
                                }.foregroundStyle(Color.mild)
                                Text(exchange.reply.answer).font(.system(size:15)).lineSpacing(5).fixedSize(horizontal:false,vertical:true).textSelection(.enabled)
                                if !exchange.reply.source.isEmpty {
                                    Label(exchange.reply.source,systemImage:"book.closed").note().textSelection(.enabled)
                                }
                            }
                        }
                    }
                    if !chat.pending.isEmpty {
                        question(chat.pending)
                        HStack { ProgressView().controlSize(.small); Text("正在查找答案…").note() }
                    }
                    Color.clear.frame(height:2).id("tail")
                }.padding(.vertical,6).padding(.trailing,6).frame(maxWidth:.infinity,alignment:.leading)
            }.onChange(of:chat.pending) {proxy.scrollTo("tail",anchor:.bottom)}
             .onChange(of:chat.exchanges.count) {proxy.scrollTo("tail",anchor:.bottom)}
             .onAppear {proxy.scrollTo("tail",anchor:.bottom)}
        }
    }
    private func question(_ line:String)->some View {
        Text(line).font(.system(size:15)).textSelection(.enabled).padding(.vertical,10).padding(.horizontal,14)
            .background(Color(0x274441),in:RoundedRectangle(cornerRadius:13)).padding(.leading,38).frame(maxWidth:.infinity,alignment:.trailing)
    }
}

private struct InterruptToggle: View {
    @ObservedObject var prefs: Preferences
    var body: some View {
        Toggle("允许插话",isOn:$prefs.allowInterruption)
            .toggleStyle(.checkbox).font(.system(size:12))
            .help("连续语音期间，溪灯回答时也收音。确认新提问后中断播报，建议戴耳机。")
    }
}

struct Composer:View {
    @ObservedObject var chat:Chat
    var compact=false
    @FocusState private var focus:Bool
    var body:some View {
        VStack(alignment:.leading,spacing:10) {
            if !chat.error.isEmpty {
                HStack {Text(chat.error).lineLimit(3).foregroundStyle(Color.coral); Spacer(); Button{chat.error=""} label: { Image(systemName:"xmark") }.buttonStyle(.plain)}
            }
            if chat.phase != .ready {
                HStack {
                    if chat.canInterrupt || chat.phase == .listening {
                        Label(chat.liveStatus,systemImage:"mic.fill").foregroundStyle(Color.fresh)
                        if chat.phase != .listening && !compact { Text(chat.phase.rawValue).note() }
                    } else {
                        Text(chat.phase == .recording ? "录音中 · \(chat.seconds) 秒" : chat.phase.rawValue).foregroundStyle(Color.fresh)
                    }
                    if chat.captureActive {
                        ProgressView(value:Double(chat.meter)).frame(maxWidth:compact ? 62 : 104)
                    }
                    Spacer()
                    Button(chat.continuous ? "退出连续语音" : "停止") {chat.cancel()}.buttonStyle(.plain).foregroundStyle(Color.coral)
                }
            }
            VStack(spacing:12) {
                TextField(compact ? "输入问题，按回车发送" : "问问溪灯，关于任务、怪物、副本或配装…", text:$chat.draft)
                    .font(.system(size:15)).textFieldStyle(.plain).focused($focus)
                    .onSubmit {
                        if chat.canStart && !chat.continuous {chat.submit()}
                    }
                HStack(spacing:9) {
                    if !chat.continuous {
                        Button{chat.toggleMic()} label:{
                            Label(chat.phase == .recording ? "结束并发送" : "按一下说话",systemImage:chat.phase == .recording ? "stop.circle" : "mic")
                        }.buttonStyle(KeyButton(compact:true)).disabled(!chat.canStart && chat.phase != .recording)
                            .help("单次提问 \(chat.shortcut)")
                        Button {chat.toggleMic(loop:true)} label:{
                            Label("连续语音",systemImage:"waveform")
                        }.buttonStyle(KeyButton(compact:true)).disabled(!chat.canStart)
                            .help(chat.loopShortcut.isEmpty ? "开启连续语音" : "连续语音开关 · \(chat.loopShortcut)")
                        if !compact { InterruptToggle(prefs:chat.prefs).disabled(!chat.canStart) }
                    } else {
                        Label(chat.canInterrupt ? "可插话 · 建议戴耳机" : (chat.phase == .listening ? "轮流对话" : "轮流对话 · 暂停识别"),systemImage:"waveform").note()
                    }
                    Spacer()
                    if !compact && chat.continuous && !chat.loopShortcut.isEmpty {
                        Text(chat.loopShortcut).font(.system(size:12,weight:.medium)).foregroundStyle(Color.mild)
                            .help("全局开启或退出连续语音")
                    }
                    Button {chat.submit()} label:{ Label("发送",systemImage:"paperplane.fill") }
                        .buttonStyle(KeyButton(primary:true,compact:compact)).disabled(chat.draft.trimmingCharacters(in:.whitespacesAndNewlines).isEmpty || !chat.canStart || chat.continuous)
                }
            }.panel(compact ? 10 : 14)
             .overlay(RoundedRectangle(cornerRadius:12).stroke(focus ? Color.gold.opacity(0.8) : Color.clear))
            if !compact && chat.phase == .ready {
                HStack {
                    Text(chat.microphone.map{"输入 · "+$0} ?? "未检测到麦克风，可打字提问").lineLimit(1)
                    if !chat.shortcut.isEmpty {Text("单次 \(chat.shortcut)")}
                    if !chat.loopShortcut.isEmpty {Text("连续 \(chat.loopShortcut)")}
                    Spacer()
                    Button("语音设置"){chat.settings = .mic}.buttonStyle(.plain)
                }.font(.system(size:12)).foregroundStyle(Color.mild)
            }
        }.onChange(of:chat.draftFocus){focus=true}.onAppear { if !compact {focus=true} }
    }
}

struct FloatView:View {
    @ObservedObject var chat:Chat
    var body:some View {
        VStack(spacing:10) {
            HStack {
                Lamp(size:32,ice:chat.prefs.ice)
                Text("溪灯").font(.headline)
                Spacer()
                VoiceMenu(chat:chat)
                Button { chat.window?.makeKeyAndOrderFront(nil);NSApp.activate() } label: {Image(systemName:"macwindow")}.help("显示主窗口")
                Button { chat.setFloat?(false) } label: {Image(systemName:"xmark")}.help("关闭浮窗")
            }.buttonStyle(.plain)
            Divider()
            if chat.exchanges.isEmpty && chat.pending.isEmpty {
                Text("按 \(chat.shortcut.isEmpty ? "麦克风" : chat.shortcut) 提问，或输入任务名称。").note().frame(maxWidth:.infinity,maxHeight:.infinity)
            } else {Transcript(chat:chat)}
            Composer(chat:chat,compact:true)
        }.padding(12).frame(minWidth:360,minHeight:240).foregroundStyle(Color.ink).background(Color.bg).tint(.gold).environment(\.colorScheme,.dark)
    }
}
