import SwiftUI
import Foundation

enum SettingsPage: String, CaseIterable, Identifiable {
    case model = "模型接入", mic = "语音输入", voice = "语音播报", game = "游戏画面", study = "会话复盘", control = "游戏操作", skills = "Skill 管理", knowledge = "知识与记忆", appearance = "外观与浮窗"
    var id: String { rawValue }
    var icon: String {
        switch self {
        case .model: return "cpu"
        case .mic: return "mic"
        case .voice: return "speaker.wave.2"
        case .game: return "macwindow"
        case .study: return "clock.arrow.circlepath"
        case .control: return "gamecontroller"
        case .skills: return "square.grid.2x2"
        case .knowledge: return "books.vertical"
        case .appearance: return "paintpalette"
        }
    }
}
struct QuickQuestion: Identifiable, Codable, Equatable {
    var id = UUID()
    var text: String
}
@MainActor final class Preferences: ObservableObject {
    private static let db = UserDefaults.standard
    static let initial = ["赤脊山的飞行点在哪？","死亡矿井怎么走？","悬赏黑石氏族怎么做？"].map {QuickQuestion(text:$0)}
    @Published var port=Preferences.db.string(forKey:"port") ?? "8017" { didSet {Self.db.set(port,forKey:"port"); resetProbe()} }
    @Published var model=Preferences.db.string(forKey:"model") ?? "qwen4-splash" { didSet {Self.db.set(model,forKey:"model"); resetProbe()} }
    @Published var allowInterruption = Preferences.db.bool(forKey:"allowInterruption") {
        didSet { Self.db.set(allowInterruption,forKey:"allowInterruption") }
    }
    @Published var quickVoice = (Preferences.db.object(forKey:"quickVoice") as? Bool) ?? true {
        didSet { Self.db.set(quickVoice,forKey:"quickVoice") }
    }
    @Published var completePlayback = Preferences.db.bool(forKey:"completePlayback") {
        didSet { Self.db.set(completePlayback,forKey:"completePlayback") }
    }
    @Published var ice=Preferences.db.bool(forKey:"ice") { didSet {Self.db.set(ice,forKey:"ice")} }
    @Published var volume=(Preferences.db.object(forKey:"volume") as? Double) ?? 0.85 { didSet {Self.db.set(volume,forKey:"volume")} }
    @Published var remember=(Preferences.db.object(forKey:"memory") as? Bool) ?? true { didSet {Self.db.set(remember,forKey:"memory")} }
    @Published var preference=Preferences.db.string(forKey:"preference") ?? "" { didSet {Self.db.set(preference,forKey:"preference")} }
    @Published var detail=Preferences.db.bool(forKey:"detail") { didSet {Self.db.set(detail,forKey:"detail")} }
    @Published var quick: [QuickQuestion] = (try? JSONDecoder().decode([QuickQuestion].self, from:Preferences.db.data(forKey:"quick") ?? Data())) ?? Preferences.initial {
        didSet {Self.db.set(try? JSONEncoder().encode(quick),forKey:"quick")}
    }
    @Published var reachable=false
    @Published var probeStatus="未检测"
    @Published var models:[String]=[]
    @Published var checking=false
    private var probe:Task<Void,Never>?
    func resetProbe(){
        probe?.cancel()
        checking=false
        reachable=false
        models=[]
        probeStatus="未检测"
    }
    func test() {
        resetProbe()
        guard let p=UInt16(port),p>=1024 else {probeStatus="端口无效";return}
        probeStatus="正在检测…";checking=true
        probe=Task {
            do {
                let bytes=try await LocalCommand.run(Chat.backend,["models",String(p)])
                let ids=try JSONDecoder().decode([String].self,from:bytes)
                try Task.checkCancellation()
                models=ids
                reachable=ids.contains(model)
                probeStatus=reachable ? "已连接" : "接口可用，请选择列表中的模型"
            } catch {
                if Task.isCancelled {return}
                probeStatus="未连接，请检查本机模型服务"
            }
            checking=false
        }
    }
}
struct Entry:Identifiable,Decodable {
    let id:String, name:String, kind:String, hint:String, source:String
    var label:String { ["quest":"任务","npc":"角色","zone":"地区","instance":"副本","monster":"怪物","topic":"知识"][kind] ?? "资料" }
}
struct SearchResult:Decodable { let matches:[Entry] }
@MainActor final class Library: ObservableObject {
    @Published var query = ""
    @Published var items:[Entry]=[]
    @Published var info = ""
    private var search: Task<Void,Never>?
    func look(_ term:String? = nil) {
        if let term { query=term }
        search?.cancel()
        items=[];info=""
        let text=query.trimmingCharacters(in:.whitespacesAndNewlines)
        if text.isEmpty {return}
        info="正在查找…"
        search=Task {
            do {
                let raw=try await LocalCommand.run(Chat.backend,["search"],input:Data(text.utf8))
                try Task.checkCancellation()
                items=try JSONDecoder().decode(SearchResult.self,from:raw).matches
                info=items.isEmpty ? "本地资料未收录，试试任务名或地点。" : ""
            } catch { if !Task.isCancelled {info=error.localizedDescription} }
        }
    }
}
