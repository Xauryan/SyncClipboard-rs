import CScUI
import Foundation
import Network

typealias Fields = [String: Any]

enum Page {
    case history, onboarding, create, join, invite, settings, service, devices, policy, vault

    static func launch(_ arguments: [String]) -> Page? {
        if arguments.contains("--onboarding") { return .onboarding }
        if arguments.contains("--add-device") { return .invite }
        if arguments.contains("--settings") { return .settings }
        if arguments.contains("--history") { return .history }
        return nil
    }
}

struct Failure: LocalizedError {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}

struct Matrix {
    let width: Int
    let modules: [UInt8]

    init?(_ value: Any?) {
        guard let data = value as? Fields, let width = data["width"] as? Int, (1...177).contains(width),
              let modules = data["modules"] as? [UInt8], modules.count == width * width else { return nil }
        self.width = width
        self.modules = modules
    }
}

struct Reply {
    let fields: Fields
    let qr: Matrix?

    init(_ data: Data) throws {
        guard let result = try JSONSerialization.jsonObject(with: data) as? Fields else {
            throw Failure("无法解析后台服务响应")
        }
        if let error = result["error"] as? String { throw Failure(error) }
        if let body = result["response"] as? Fields { fields = body }
        else if result["response"] as? String == "Ok" { fields = [:] }
        else { throw Failure("后台服务未确认请求") }
        qr = Matrix(result["qr"])
    }

    func value<T>(_ key: String) throws -> T {
        guard let value = fields[key] as? T else { throw Failure("后台服务未返回 " + key) }
        return value
    }
}

struct Runtime {
    let state: String
    let paused: Bool
    let online: Bool
    let pending: Int
    let approvals: Int
    let endpoint: String
    let error: String?
    var encrypted: Bool { state.hasPrefix("Vault") }
    var ready: Bool { state == "PlainReady" || state == "VaultReady" }

    init(_ reply: Reply) throws {
        let body: Fields = try reply.value("Runtime")
        guard let state = body["state"] as? String else { throw Failure("后台服务未返回状态") }
        self.state = state
        paused = body["paused"] as? Bool == true
        online = body["online"] as? Bool == true
        pending = body["pending"] as? Int ?? 0
        approvals = body["pending_approvals"] as? Int ?? 0
        endpoint = body["endpoint"] as? String ?? ""
        error = body["error"] as? String
    }

    var label: String {
        if state == "Unpaired" { return "尚未配对" }
        if state == "VaultLocked" { return "加密空间已锁定" }
        if state == "VaultPendingApproval" { return "等待管理员审批" }
        if paused { return "同步已暂停" }
        return (online ? "同步在线" : "离线") + " · 待发送 \(pending)"
    }
}

enum Daemon {
    private static let queue = DispatchQueue(label: "org.syncclip.control", qos: .userInitiated)

    private static func exchange(_ data: Data) throws -> Data {
        let json = String(decoding: data, as: UTF8.self)
        guard let pointer = json.withCString({ sc_ui_control(nil, $0) }) else {
            throw Failure("无法连接后台服务")
        }
        defer { sc_ui_free(pointer) }
        return Data(bytes: pointer, count: strlen(pointer))
    }

    static func call(_ request: Any) throws -> Reply {
        let data = try JSONSerialization.data(withJSONObject: request, options: .fragmentsAllowed)
        return try Reply(exchange(data))
    }

    @MainActor
    static func request(_ request: Any, completion: @escaping @MainActor (Result<Reply, Error>) -> Void) {
        // Only immutable bytes cross the queue boundary. Keep the JSON objects
        // and the completion on the main actor, and the blocking C call off it.
        Task {
            do {
                let data = try JSONSerialization.data(withJSONObject: request, options: .fragmentsAllowed)
                let reply: Data = try await withCheckedThrowingContinuation { continuation in
                    queue.async { continuation.resume(with: Result { try exchange(data) }) }
                }
                completion(.success(try Reply(reply)))
            } catch { completion(.failure(error)) }
        }
    }

    static func compact(_ text: String) -> String {
        text.filter { !$0.isWhitespace }
    }

    static func invitation(_ input: String, address: String) throws -> String {
        let uri = compact(input)
        guard !uri.isEmpty else { throw Failure("请先粘贴管理员发来的一次性邀请码") }
        let address = compact(address)
        guard !address.isEmpty else { return uri }
        var fields = uri.components(separatedBy: "&")
        guard !address.contains("&"), let i = fields.firstIndex(where: { $0.hasPrefix("ep=") }) else {
            throw Failure("请核对邀请码和候选地址")
        }
        fields[i] = "ep=" + address
        return fields.joined(separator: "&")
    }
}

// A draft address check sends no data. The authenticated pairing and sync
// connections remain entirely in the daemon.
@MainActor
final class EndpointTest {
    private var connection: NWConnection?
    var isRunning: Bool { connection != nil }
    private var generation = 0
    private var deadline: Task<Void, Never>?
    private var complete: (@MainActor (String, Bool) -> Void)?
    private var start = ContinuousClock.now

    func cancel() {
        generation += 1
        deadline?.cancel()
        deadline = nil
        connection?.cancel()
        connection = nil
        complete = nil
    }

    // Only a validated DNS name or a numeric address may reach Network.framework.
    // Never infer a host from an invitation that happens to end in a port.
    private static func parseHost(_ host: Substring) -> NWEndpoint.Host? {
        if host.first == "[", host.last == "]" {
            let literal = host.dropFirst().dropLast()
            guard literal.contains(":"),
                  literal.allSatisfy({ $0.isASCII && ($0.isHexDigit || $0 == ":" || $0 == ".") }),
                  let ip = IPv6Address(String(literal)) else { return nil }
            return .ipv6(ip)
        }
        guard !host.isEmpty, host.utf8.count <= 253 else { return nil }
        if host.allSatisfy({ $0.isASCII && ($0.isNumber || $0 == ".") }) {
            guard let ip = IPv4Address(String(host)) else { return nil }
            return .ipv4(ip)
        }
        for label in host.split(separator: ".", omittingEmptySubsequences: false) {
            guard (1...63).contains(label.utf8.count), label.first != "-", label.last != "-",
                  label.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "-") }) else {
                return nil
            }
        }
        return .name(String(host), nil)
    }

    func run(_ endpoint: String, completion: @escaping @MainActor (String, Bool) -> Void) throws {
        cancel()
        guard let colon = endpoint.lastIndex(of: ":"),
              let host = Self.parseHost(endpoint[..<colon]),
              endpoint[endpoint.index(after: colon)...].allSatisfy({ $0.isASCII && $0.isNumber }),
              let number = UInt16(endpoint[endpoint.index(after: colon)...]), number > 0,
              let port = NWEndpoint.Port(rawValue: number) else {
            throw Failure("请填写服务器地址和端口，如 192.168.1.10:8765")
        }
        let probe = NWConnection(host: host, port: port, using: .tcp)
        connection = probe
        complete = completion
        start = .now
        let version = generation
        probe.stateUpdateHandler = { [weak self] state in
            let success: Bool
            switch state {
            case .ready: success = true
            case .failed: success = false
            default: return
            }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.generation == version else { return }
                self.finish(success)
            }
        }
        deadline = Task { @MainActor [weak self, version] in
            do { try await Task.sleep(for: .seconds(3)) } catch { return }
            guard let self, self.generation == version else { return }
            self.finish(false)
        }
        probe.start(queue: .main)
    }

    private func finish(_ success: Bool) {
        let elapsed = start.duration(to: .now).components
        let ms = elapsed.seconds * 1000 + elapsed.attoseconds / 1_000_000_000_000_000
        let callback = complete
        cancel()
        callback?(success ? "地址已连通 · \(ms) ms（尚未验证身份）" : "无法连接，请检查网络、服务器地址和端口", success)
    }
}
