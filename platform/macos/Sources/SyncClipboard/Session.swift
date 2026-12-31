import CScUI
import Foundation

struct Row: Decodable {
    let itemId: [UInt8]
    let recordRev: Int64
    let kind: String
    let preview: String
    let title: String?
    let tags: [String]
    let starred: Bool
    let pinned: Bool
    let deleted: Bool
}

struct Patch: Decodable {
    struct Snapshot: Decodable { let revision: UInt64; let rows: [Row] }
    struct Batch: Decodable {
        struct Op: Decodable {
            struct AppendRows: Decodable { let rows: [Row] }
            let Append: AppendRows
        }
        let baseRevision: UInt64
        let newRevision: UInt64
        let ops: [Op]
    }
    struct Thumbnail: Decodable { let itemId: [UInt8]; let contentRev: Int64; let path: String }
    struct ThumbnailError: Decodable { let error: String }
    struct Result: Decodable { let itemId: [UInt8]?; let error: String?; let handoff: Bool }
    struct Roster: Decodable { let pending: Int }
    let RosterChanged: Roster?
    struct Status: Decodable { let online: Bool }
    let ResetSnapshot: Snapshot?
    let ApplyPatch: Batch?
    let ThumbnailReady: Thumbnail?
    let ThumbnailFailed: ThumbnailError?
    let CommandResult: Result?
    let StatusUpdated: Status?
}

// A blocking receiver runs off the main thread. Only delivered patches wake
// AppKit. The receiver retains the handle through its final poll.
final class Session {
    private let handle: OpaquePointer
    var report: ((String) -> Void)?

    init?() {
        let ttl = UInt32(ProcessInfo.processInfo.environment["SC_UI_TTL"] ?? "12") ?? 12
        guard let pointer = sc_ui_create(nil, ttl) else { return nil }
        handle = pointer
    }

    func send(_ action: Any) {
        guard let data = try? JSONSerialization.data(withJSONObject: action, options: .fragmentsAllowed),
              let json = String(data: data, encoding: .utf8),
              json.withCString({ sc_ui_send(handle, $0) }) else {
            report?("历史会话不可用，请重新打开历史")
            return
        }
    }

    func receive(_ apply: @escaping (Patch?) -> Void) {
        DispatchQueue.global(qos: .userInitiated).async { [self] in
            let decoder = JSONDecoder()
            decoder.keyDecodingStrategy = .convertFromSnakeCase
            while true {
                guard let raw = sc_ui_poll(handle, 1000) else { continue }
                let data = Data(bytes: raw, count: strlen(raw))
                sc_ui_free(raw)
                if (try? decoder.decode(String.self, from: data)) == "ShouldExit" {
                    DispatchQueue.main.async { apply(nil) }
                    return
                }
                do {
                    let patch = try decoder.decode(Patch.self, from: data)
                    DispatchQueue.main.async { apply(patch) }
                } catch {
                    DispatchQueue.main.async { self.report?(error.localizedDescription) }
                }
            }
        }
    }

    deinit { sc_ui_destroy(handle) }
}
