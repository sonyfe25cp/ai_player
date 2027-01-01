import Foundation
import Darwin

/// One child, no listening socket. A failed, cancelled or late exchange retires
/// both pipes before the next turn, so an old transcript can never be reused.
@MainActor final class LocalASR {
    private let python: URL
    private let script: URL
    private var worker: Task<Worker, Error>?
    private weak var active: Worker?
    private var epoch = 0
    private var busy = false
    private var waiting: [CheckedContinuation<Void, Never>] = []

    init(python: URL, script: URL) {
        self.python = python
        self.script = script
    }

    func warmUp() {
        if worker == nil {
            worker = Task.detached(priority: .userInitiated) { [python, script] in
                try Task.checkCancellation()
                return try Worker(python: python, script: script)
            }
        }
    }

    func shutdown() {
        epoch += 1
        active?.terminate()
        worker?.cancel()
        worker = nil
    }

    func recognize(_ audio: Data, fallback: @MainActor () async throws -> String) async throws -> String {
        let session = epoch
        if busy {
            await withCheckedContinuation { waiting.append($0) }
        }
        busy = true
        defer {
            if waiting.isEmpty { busy = false }
            else { waiting.removeFirst().resume() }
        }
        try Task.checkCancellation()
        guard session == epoch else { throw CancellationError() }
        warmUp()
        let result: String
        do {
            guard let worker else { throw CocoaError(.fileReadUnknown) }
            let child = try await worker.value
            try Task.checkCancellation()
            guard session == epoch else { throw CancellationError() }
            active = child
            defer { active = nil }
            result = try await child.exchange(audio)
        } catch {
            guard session == epoch else { throw CancellationError() }
            worker = nil
            try Task.checkCancellation()
            result = try await fallback()
        }
        try Task.checkCancellation()
        guard session == epoch else { throw CancellationError() }
        return result
    }

    private final class Worker: Sendable {
        private let process = Process()
        private let input: FileHandle
        private let output: FileHandle
        private struct Response: Decodable { let id, text: String }
        private enum Failure: Error { case pipe, timeout, invalid }

        init(python: URL, script: URL) throws {
            let stdin = Pipe(), stdout = Pipe()
            input = stdin.fileHandleForWriting
            output = stdout.fileHandleForReading
            for handle in [input, output] {
                let fd = handle.fileDescriptor
                let flags = fcntl(fd, F_GETFL)
                guard flags >= 0, fcntl(fd, F_SETFL, flags | O_NONBLOCK) == 0 else { throw Failure.pipe }
            }
            guard fcntl(input.fileDescriptor, F_SETNOSIGPIPE, 1) == 0 else { throw Failure.pipe }
            process.executableURL = python
            process.arguments = ["-I", "-B", script.path]
            process.standardInput = stdin
            process.standardOutput = stdout
            process.standardError = FileHandle.nullDevice
            try process.run()
        }

        func terminate() {
            if process.isRunning { process.terminate() }
        }

        deinit {
            try? input.close()
            try? output.close()
            terminate()
        }

        // Nonblocking descriptors bound both directions, even when the child
        // stops reading mid-recording or never flushes a complete response.
        func exchange(_ audio: Data) async throws -> String {
            guard !audio.isEmpty, audio.count <= 1_048_576 else { throw Failure.invalid }
            let deadline = ContinuousClock.now + .seconds(8)
            let id = UUID().uuidString
            var frame = Data("\(id) \(audio.count)\n".utf8)
            frame.append(audio)
            var offset = 0
            var chunk = [UInt8](repeating: 0, count: 4096)
            var line = Data()
            while true {
                try Task.checkCancellation()
                guard ContinuousClock.now < deadline else { throw Failure.timeout }
                let writing = offset < frame.count
                let n: Int
                if writing {
                    n = frame.withUnsafeBytes {
                        Darwin.write(input.fileDescriptor, $0.baseAddress!.advanced(by: offset), $0.count - offset)
                    }
                } else {
                    n = Darwin.read(output.fileDescriptor, &chunk, chunk.count)
                }
                if n < 0 && (errno == EAGAIN || errno == EINTR) {
                    try await Task.sleep(for: .milliseconds(5))
                    continue
                }
                guard n > 0 else { throw Failure.pipe }
                if writing {
                    offset += n
                } else {
                    line.append(contentsOf: chunk.prefix(n))
                    guard line.count <= 16_384 else { throw Failure.invalid }
                    if line.last == 10 {
                        let response = try JSONDecoder().decode(Response.self, from: line)
                        guard response.id == id else { throw Failure.invalid }
                        return response.text.trimmingCharacters(in: .whitespacesAndNewlines)
                    }
                }
            }
        }
    }
}
