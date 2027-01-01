import SwiftUI
import AppKit

struct MainView:View {
    @ObservedObject var chat:Chat
    @ObservedObject var prefs:Preferences
    @ObservedObject var scene:SceneCapture
    var body:some View {
        VStack(spacing:0) {
            header
            Divider()
            if let page=chat.settings {
                SettingsView(chat:chat,prefs:prefs,scene:scene,page:page)
            } else {
                HStack(spacing:0) {
                    Rail(chat:chat,scene:scene,library:chat.library)
                        .frame(minWidth:295,idealWidth:330,maxWidth:356)
                        .background(Color.rail)
                    Divider()
                    Conversation(chat:chat,prefs:prefs,scene:scene)
                        .frame(minWidth:570,maxWidth:.infinity,maxHeight:.infinity)
                }
            }
        }
        .frame(minWidth:925,minHeight:615)
        .foregroundStyle(Color.ink).background(Color.bg).tint(.gold).environment(\.colorScheme,.dark)
        .onExitCommand { if chat.settings != nil {chat.settings=nil} else if chat.phase != .ready {chat.cancel()} }
    }
    private var header:some View {
        HStack(spacing:13) {
            Lamp(size:50,ice:prefs.ice,active:chat.phase != .ready)
            Text("溪灯").font(.system(size:23,weight:.semibold))
            Text("XIDENG").font(.system(size:12,weight:.medium)).tracking(2).foregroundStyle(Color.gold)
            Divider().frame(height:22).padding(.horizontal,5)
            Text("魔兽世界 · 无限服").foregroundStyle(Color.mild).lineLimit(1)
            Spacer()
            if chat.phase != .ready || chat.continuous {
                Button {chat.cancel()} label:{ Label(chat.continuous ? "退出连续语音" : (chat.speaking ? "停止播报" : "取消"),systemImage:"stop.fill") }
                    .buttonStyle(KeyButton(compact:true))
            }
            Button {chat.settings = .control} label: {
                Label("只读",systemImage:"eye").foregroundStyle(Color.fresh).font(.system(size:13))
            }.buttonStyle(.plain).help("仅观察和问答")
            Button {chat.setFloat?(!chat.floating)} label: {
                Label(chat.floating ? "收起浮窗" : "桌面浮窗", systemImage:"macwindow.on.rectangle")
            }.buttonStyle(KeyButton())
            Button { chat.settings = chat.settings == nil ? .model : nil } label: {
                Label(chat.settings == nil ? "设置" : "返回对话",systemImage:chat.settings == nil ? "gearshape" : "arrow.left")
            }.buttonStyle(KeyButton()).keyboardShortcut(",",modifiers:.command)
        }.padding(.horizontal,20).frame(height:66).background(Color.rail)
    }
}

struct CaptureControls:View {
    @ObservedObject var chat: Chat
    @ObservedObject var scene:SceneCapture
    var body:some View {
        VStack(alignment:.leading,spacing:11) {
            HStack {
                Picker("选择游戏窗口",selection:$scene.selection){
                    Text(scene.windows.isEmpty ? "选择游戏窗口" : "请选择窗口").tag(UInt32(0))
                    ForEach(scene.windows) { Text($0.title).lineLimit(1).tag($0.id) }
                }.labelsHidden().lineLimit(1).frame(maxWidth:.infinity,alignment:.leading).disabled(scene.running)
                Button{scene.refresh()} label:{
                    Image(systemName:"arrow.clockwise").frame(width:16)
                }.buttonStyle(KeyButton(compact:true)).help("刷新窗口列表并检查屏幕录制权限").disabled(scene.running || scene.busy)
            }
            HStack(spacing:8) {
                Button {
                    if scene.running {scene.stop()}
                    else if scene.selection == 0 {scene.refresh()}
                    else {scene.start()}
                } label: {
                    Label(scene.running ? "停止捕捉" : scene.selection == 0 ? "刷新窗口" : "开始捕捉",systemImage:scene.running ? "stop.fill" : scene.selection == 0 ? "macwindow" : "play.fill")
                        .frame(maxWidth:.infinity)
                }.buttonStyle(KeyButton(primary:!scene.running)).disabled(!scene.running && scene.busy)
                if scene.image != nil && !scene.running {
                    Button("清除图片"){scene.stop()}.buttonStyle(KeyButton())
                } else {
                    Button { chat.importImage() } label: { Label("导入图片",systemImage:"photo") }
                    .buttonStyle(KeyButton()).disabled(scene.running || scene.busy)
                }
            }
            Text(scene.status == "未读取画面" ? "打开游戏后刷新窗口，选择魔兽世界。" : scene.status).note()
        }
    }
}

struct Rail:View {
    @ObservedObject var chat:Chat
    @ObservedObject var scene:SceneCapture
    @ObservedObject var library:Library
    var body:some View {
        ScrollView {
            VStack(alignment:.leading,spacing:15) {
                HStack {
                    Head("游戏实况","macwindow")
                    Spacer()
                    if scene.busy { ProgressView().controlSize(.small) }
                    Status(text:scene.running ? "捕捉中" : scene.image != nil ? "已导入" : "未捕捉",good:scene.image != nil)
                }
                ZStack {
                    if let image=scene.image {
                        Color.bg.overlay { Image(nsImage:image).resizable().scaledToFit() }
                    } else { Valley() }
                }
                .aspectRatio(16/9,contentMode:.fit).clipShape(RoundedRectangle(cornerRadius:11))
                .overlay(RoundedRectangle(cornerRadius:11).stroke(Color.line))
                CaptureControls(chat:chat,scene:scene)
                Divider()
                HStack {
                    Head("近期观测","waveform.path.ecg")
                    Spacer()
                    if let updated=scene.updated { Text(updated,style:.time).note() }
                }
                if scene.text.isEmpty {
                    Text("识别到的任务名、地点和进度会显示在这里。").note()
                } else {
                    Text(scene.text.prefix(240)).lineLimit(6).textSelection(.enabled)
                    Button("查看识别全文"){ chat.settings = .game }.buttonStyle(.plain).foregroundStyle(Color.gold)
                }
                Divider()
                HStack {
                    Head("游戏资料","book.closed")
                    Spacer()
                    Button { chat.settings = .study } label: {
                        Label("会话复盘",systemImage:"clock.arrow.circlepath")
                    }.buttonStyle(.plain).foregroundStyle(Color.gold)
                        .help("查看九职业要点与三个离线复盘样例")
                }
                LibraryView(chat:chat,lib:library)
            }.padding(19).frame(maxWidth:.infinity,alignment:.leading)
        }.frame(maxHeight:.infinity)
    }
}

struct LibraryView:View {
    @ObservedObject var chat:Chat
    @ObservedObject var lib:Library
    var body:some View {
        VStack(alignment:.leading,spacing:11) {
            HStack {
                Image(systemName:"magnifyingglass").foregroundStyle(Color.mild)
                TextField("任务、地点或副本",text:$lib.query).textFieldStyle(.plain).onSubmit{lib.look()}
                Button("查询"){lib.look()}.buttonStyle(.plain).foregroundStyle(Color.gold)
            }.panel(10)
            if lib.items.isEmpty && lib.info.isEmpty {
                HStack {
                    ForEach(["闪金镇","赤脊山","剿灭狗头人"],id:\.self) { term in
                        Button(term){lib.look(term)}.buttonStyle(KeyButton(compact:true))
                    }
                }
            }
            if !lib.info.isEmpty { Text(lib.info).note() }
            ForEach(lib.items) { e in
                VStack(alignment:.leading,spacing:7) {
                    HStack {
                        Text(e.name).bold()
                        Spacer()
                        Text(e.label).note()
                    }
                    Text(e.hint).font(.system(size:13)).lineSpacing(3).fixedSize(horizontal:false,vertical:true).textSelection(.enabled)
                    HStack {
                        if let url=URL(string:e.source), url.scheme == "https" {Link("资料来源 ↗",destination:url).font(.caption).foregroundStyle(Color.mild)}
                        Spacer()
                        Button("向溪灯提问") { chat.fill(e.name + (e.kind == "quest" ? "怎么做？" : "在哪里？")) }
                            .buttonStyle(.plain).foregroundStyle(Color.gold)
                    }
                }.panel(12)
            }
        }
    }
}

struct VoiceMenu:View {
    @ObservedObject var chat:Chat
    var body:some View {
        Menu {
            Button("仅文字"){chat.voice=""}
            ForEach(["jingjing-","ganyu-"],id:\.self) { prefix in
                Divider()
                ForEach(chat.voices.filter{$0.id.hasPrefix(prefix)}) { item in
                    Button{chat.voice=item.id} label:{
                        if item.id == chat.voice {Label(item.name,systemImage:"checkmark")} else {Text(item.name)}
                    }
                }
            }
            Menu("Mac 系统声音") {
                ForEach(chat.voices.filter{$0.id.hasPrefix("apple.")}) {item in
                    Button(item.name){chat.voice=item.id}
                }
            }
        } label: {
            Label(chat.voiceName,systemImage:chat.voice.isEmpty ? "speaker.slash" : "speaker.wave.2").lineLimit(1)
        }.menuStyle(.borderlessButton).fixedSize().help("选择语音包，切换时保留上下文")
    }
}
