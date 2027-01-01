import AppKit
import SwiftUI
import UniformTypeIdentifiers

/// Only the two offline review subcommands of the bundled branch CLI are used.
@MainActor final class StudyLibrary: ObservableObject {
    struct Profile: Decodable {
        let `class`, focus, source: String
    }
    struct Scenario: Decodable {
        let scenario, reviewFocus, source: String
        var name: String { StudyLibrary.scenarioNames[scenario] ?? scenario }
    }
    private struct Catalog: Decodable {
        let mode: String
        let profiles: [Profile]
        let scenarios: [Scenario]
    }
    struct Report: Decodable {
        let scenario: String
        let inputDispatch, durationLimitReached: Bool
        let elapsedMs, acceptedSamples, rejectedSamples, interruptions, confirmedChanges: Int
        let observedOutcomes, observedRecoveries, observedExits, episodesStarted, episodesWithoutOutcome: Int
        let finalPhase, pendingPhase: String?
        var duration: String {
            let s = elapsedMs / 1000
            return String(format: "%02d:%02d:%02d", s / 3600, s / 60 % 60, s % 60)
        }
        static func phase(_ value: String?) -> String {
            let names = ["preparation":"准备", "travel":"赶路", "engagement":"交战",
                         "recovery":"恢复", "outcome":"结局", "exit":"退出", "unknown":"未知"]
            return value.flatMap { names[$0] } ?? "未确认"
        }
    }
    nonisolated static let scenarioNames = ["quest":"任务", "farming":"刷怪", "battleground":"战场"]
    @Published private(set) var profiles: [Profile] = []
    @Published private(set) var scenarios: [Scenario] = []
    @Published private(set) var report: Report?
    @Published private(set) var source = ""
    @Published private(set) var busy = false
    @Published private(set) var error = ""
    @Published var selectedClass = ""
    private let resources = Bundle.main.resourceURL!

    private func run<T: Decodable>(_ args: [String]) async throws -> T {
        let data = try await LocalCommand.run(resources.appendingPathComponent("wow"), args)
        try Task.checkCancellation()
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return try decoder.decode(T.self,from:data)
    }

    func load() async {
        guard !busy, profiles.isEmpty else { return }
        busy = true
        defer { busy = false }
        error = ""
        do {
            let result: Catalog = try await run(["study-profiles"])
            guard result.mode == "read_only", let first = result.profiles.first,
                  !result.scenarios.isEmpty else { throw ChatError("复盘资料不可用。") }
            profiles = result.profiles
            selectedClass = first.class
            scenarios = result.scenarios
        } catch {
            if !Task.isCancelled { self.error = "无法加载复盘资料，请检查溪灯应用是否完整。" }
        }
    }

    func replayExample(_ key: String) async {
        guard let name = Self.scenarioNames[key] else { return }
        let file = resources.appendingPathComponent("study/\(key).json")
        await replay(file, example: name)
    }

    func chooseFile() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.json]
        panel.allowsMultipleSelection = false
        panel.canChooseDirectories = false
        panel.message = "选择本地人工标注 JSON，最多 4 MiB。"
        guard panel.runModal() == .OK, let url = panel.url else { return }
        Task { await replay(url) }
    }

    func clear() {
        report = nil
        source = ""
        error = ""
    }

    func replay(_ url: URL, example: String? = nil) async {
        guard !busy else { return }
        clear()
        busy = true
        defer { busy = false }
        guard url.isFileURL, url.pathExtension.lowercased() == "json" else {
            error = "请选择本地 JSON 标注文件。"
            return
        }
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        do {
            // A corrected file can be re-imported at the same URL. Read fresh attributes.
            let info = try FileManager.default.attributesOfItem(atPath:url.path)
            guard info[.type] as? FileAttributeType == .typeRegular, let size = info[.size] as? NSNumber,
                  size.int64Value > 0, size.int64Value <= 4 * 1024 * 1024 else {
                error = "请选择非空的普通 JSON 文件，最大 4 MiB。"
                return
            }
            let result: Report = try await run(["study-replay",url.path])
            guard !result.inputDispatch, Self.scenarioNames[result.scenario] != nil else {
                error = "未收到有效的只读报告。"
                return
            }
            source = example.map { "\($0) · 人工示例" } ?? url.lastPathComponent
            report = result
        } catch {
            if Task.isCancelled { return }
            if example != nil { self.error = "无法读取内置示例，请检查溪灯应用是否完整。" }
            else if error.localizedDescription.contains("样本数量无效") {
                self.error = "请提供 1 至 36,001 条标注。"
            } else {
                self.error = "无法分析文件，请检查读取权限、场景名称及每条标注的序号、时间和阶段。"
            }
        }
    }
}

struct StudyView: View {
    @ObservedObject var study: StudyLibrary

    var body: some View {
        VStack(alignment:.leading,spacing:18) {
            VStack(alignment:.leading,spacing:14) {
                HStack {
                    Head("标注复盘","list.bullet.rectangle")
                    Spacer()
                    if study.busy { ProgressView().controlSize(.small) }
                    Status(text:"本机只读",good:true)
                }
                Text("先试一份人工示例，或导入自己的 JSON 标注。只分析标注中的阶段变化，不采集游戏画面或解析视频。").note()
                HStack(spacing:10) {
                    ForEach(study.scenarios,id:\.scenario) { item in
                        Button("\(item.name)示例") { Task { await study.replayExample(item.scenario) } }
                    }
                    if study.scenarios.isEmpty && !study.busy {
                        Button("重新加载"){ Task { await study.load() } }
                    }
                    Spacer()
                    Button("导入标注…") { study.chooseFile() }.buttonStyle(KeyButton(primary:true))
                }.disabled(study.busy)
                if !study.error.isEmpty { Text(study.error).foregroundStyle(Color.coral) }
                if let report = study.report { summary(report) }
                DisclosureGroup("标注格式与限制") {
                    VStack(alignment:.leading,spacing:7) {
                        Text("scenario 取 quest、farming 或 battleground。samples 中的 seq 从正整数开始，ms 为相对毫秒，两个值都应递增。可用 episode 标记轮次。").note()
                        Text("phase 取 preparation、travel、engagement、recovery、outcome、exit 或 unknown。单文件最多 4 MiB、36,001 条，统计上限为 5 小时。").note()
                        Text(#"{"scenario":"quest","samples":[{"seq":1,"ms":0,"phase":"travel"},{"seq":2,"ms":1000,"phase":"travel"}]}"#)
                            .font(.system(size:12,design:.monospaced)).textSelection(.enabled)
                    }.padding(.top,6)
                }
            }.frame(maxWidth:.infinity,alignment:.leading).panel(19)
            if !study.profiles.isEmpty { focus }
        }.task { await study.load() }
    }

    @ViewBuilder private func summary(_ r: StudyLibrary.Report) -> some View {
        Divider()
        HStack {
            Text(study.source).lineLimit(1).truncationMode(.middle).bold()
            Text(r.duration).monospacedDigit().foregroundStyle(Color.fresh)
            Spacer()
            Button("清除结果"){ study.clear() }.buttonStyle(KeyButton(compact:true))
        }
        HStack {
            metric("有效标注",r.acceptedSamples)
            metric("已跳过",r.rejectedSamples)
            metric("观测断点",r.interruptions)
            metric("阶段变化",r.confirmedChanges)
            metric("已见结局",r.observedOutcomes)
        }
        let name = StudyLibrary.scenarioNames[r.scenario] ?? r.scenario
        let pending = r.pendingPhase.map { "　待确认 · \(StudyLibrary.Report.phase($0))" } ?? ""
        Text("\(name)　最后确认 · \(StudyLibrary.Report.phase(r.finalPhase))\(pending)")
        Text("共 \(r.episodesStarted) 轮，未见结局 \(r.episodesWithoutOutcome) 轮，恢复 \(r.observedRecoveries) 次，退出 \(r.observedExits) 次。连续两次相同标注才能确认阶段。").note()
        if r.durationLimitReached { Text("已达到 5 小时上限，后续标注不参与统计。").foregroundStyle(Color.coral) }
    }

    private func metric(_ name: String, _ count: Int) -> some View {
        VStack(alignment:.leading,spacing:4) {
            Text("\(count)").font(.title2.monospacedDigit()).foregroundStyle(Color.gold)
            Text(name).note()
        }.frame(maxWidth:.infinity,alignment:.leading)
    }

    private var focus: some View {
        VStack(alignment:.leading,spacing:13) {
            HStack {
                Head("复盘要点","book.closed")
                Spacer()
                Picker("职业",selection:$study.selectedClass) {
                    ForEach(study.profiles,id:\.class) { Text($0.class).tag($0.class) }
                }.fixedSize()
            }
            if let item = study.profiles.first(where:{$0.class == study.selectedClass}) {
                row(item.class,item.focus,item.source)
            }
            Divider()
            ForEach(study.scenarios,id:\.scenario) { item in
                row(item.name,item.reviewFocus,item.source)
            }
        }.frame(maxWidth:.infinity,alignment:.leading).panel(19)
    }

    private func row(_ label: String, _ detail: String, _ link: String) -> some View {
        HStack(alignment:.top,spacing:12) {
            Text(label).frame(width:65,alignment:.leading).foregroundStyle(Color.gold)
            Text(detail).note()
            Spacer()
            if let url = URL(string:link), url.scheme == "https", url.host == "www.youtube.com" {
                Link("来源 ↗",destination:url).font(.caption).foregroundStyle(Color.mild)
            }
        }
    }
}
