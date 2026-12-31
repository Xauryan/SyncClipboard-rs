import AppKit
import ServiceManagement

@MainActor
final class ActionButton: NSButton {
    private var operation: (@MainActor () -> Void)?

    convenience init(_ title: String, operation: @escaping @MainActor () -> Void) {
        self.init(frame: .zero)
        self.title = title
        self.action = #selector(performAction)
        self.bezelStyle = .rounded
        self.operation = operation
        target = self
    }

    @objc private func performAction() { operation?() }
}

@MainActor
func confirm(_ message: String) -> Bool {
    let alert = NSAlert()
    alert.messageText = message
    alert.alertStyle = .warning
    alert.addButton(withTitle: "取消")
    alert.addButton(withTitle: "继续")
    return alert.runModal() == .alertSecondButtonReturn
}

private final class QRView: NSView {
    private let matrix: Matrix
    override var isFlipped: Bool { true }

    init(_ matrix: Matrix) {
        self.matrix = matrix
        super.init(frame: .zero)
    }
    required init?(coder: NSCoder) { return nil }

    override func draw(_ dirtyRect: NSRect) {
        guard let context = NSGraphicsContext.current?.cgContext else { return }
        let width = matrix.width
        let step = floor(min(bounds.width, bounds.height) / CGFloat(width + 8))
        let left = floor((bounds.width - step * CGFloat(width)) / 2)
        let top = floor((bounds.height - step * CGFloat(width)) / 2)
        context.setShouldAntialias(false)
        context.setFillColor(NSColor.white.cgColor)
        context.fill(bounds)
        context.setFillColor(NSColor.black.cgColor)
        for (index, module) in matrix.modules.enumerated() where module != 0 {
            context.fill(CGRect(x: left + CGFloat(index % width) * step,
                                y: top + CGFloat(index / width) * step, width: step, height: step))
        }
    }
}

private final class Form: NSStackView {
    override var isFlipped: Bool { true }
}

@MainActor
final class Manager: NSObject, NSWindowDelegate {
    private let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 580, height: 640),
        styleMask: [.titled, .closable, .resizable, .miniaturizable], backing: .buffered, defer: false)
    private let form = Form()
    private let scroll = NSScrollView()
    private let message = NSTextField(wrappingLabelWithString: "")
    private let banner = NSButton(title: "", target: nil, action: nil)
    private var inputs: [String: NSTextField] = [:]
    private var switches: [String: NSButton] = [:]
    private var config: Fields = [:]
    private var generation = 0
    private var busy = false
    private var invitationID: String?
    private var polling = false
    private var scale: CGFloat = 1
    private var page: Page = .onboarding
    private var runtime: Runtime?
    private weak var pauseButton: NSButton?
    private let route: @MainActor (Page) -> Void
    private var isVisible: Bool { window.isVisible }
    var isBusy: Bool { busy }

    init(route: @escaping @MainActor (Page) -> Void) {
        self.route = route
        super.init()
        window.title = "SyncClipboard"
        window.isReleasedWhenClosed = false
        window.minSize = NSSize(width: 480, height: 420)
        window.delegate = self
        window.center()
        form.orientation = .vertical
        form.alignment = .leading
        form.spacing = 12
        scroll.hasVerticalScroller = true
        scroll.documentView = form
        form.translatesAutoresizingMaskIntoConstraints = false
        let nav = NSStackView(views: [ActionButton("历史") { route(.history) },
            ActionButton("添加设备") { route(.invite) }, ActionButton("设置") { route(.settings) }])
        banner.target = self
        banner.action = #selector(approvals)
        banner.isHidden = true
        let root = NSStackView(views: [nav, banner, scroll, message])
        root.orientation = .vertical
        root.alignment = .leading
        root.edgeInsets = NSEdgeInsets(top: 16, left: 18, bottom: 12, right: 18)
        window.contentView = root
        NSLayoutConstraint.activate([
            scroll.widthAnchor.constraint(equalTo: root.widthAnchor, constant: -36),
            message.widthAnchor.constraint(equalTo: scroll.widthAnchor),
            form.leadingAnchor.constraint(equalTo: scroll.contentView.leadingAnchor),
            form.topAnchor.constraint(equalTo: scroll.contentView.topAnchor),
            form.widthAnchor.constraint(equalTo: scroll.contentView.widthAnchor)
        ])
    }

    @objc private func approvals() { route(.vault) }

    func update(_ state: Runtime) {
        runtime = state
        pauseButton?.title = state.paused ? "恢复同步" : "暂停同步"
        banner.title = "有 \(state.approvals) 台新设备等待审批 · 查看"
        banner.isHidden = state.approvals == 0
        if isVisible, page == .settings, let login = switches["login"] {
            login.state = SMAppService.mainApp.status == .enabled ? .on : .off
        }
        if isVisible, state.ready, let id = invitationID, !polling, !busy {
            polling = true
            let version = generation
            Daemon.request(["InvitationStatus": id]) { [weak self] result in
                guard let self, version == self.generation else { return }
                self.polling = false
                do {
                    let value: Fields = try result.get().value("InvitationStatus")
                    let expired = (value["expires_at_ms"] as? Double ?? 0) <= Date().timeIntervalSince1970 * 1000
                    let consumed = value["consumed_at_ms"] is NSNumber
                    let revoked = value["revoked_at_ms"] is NSNumber
                    if consumed || revoked || expired {
                        self.clear()
                        self.note(consumed ? "邀请已使用" : (revoked ? "邀请已撤销" : "邀请已过期"))
                        self.go("生成新邀请", .invite)
                        self.go("管理设备", .devices)
                    }
                } catch { self.message.stringValue = error.localizedDescription }
            }
        }
    }

    func windowWillClose(_ notification: Notification) { clear() }

    func close() { window.close() }

    func show(_ destination: Page, runtime: Runtime, config: Fields) {
        clear()
        page = destination
        self.config = config
        scale = CGFloat(config["ui_zoom_percent"] as? Int ?? 100) / 100
        message.stringValue = runtime.error ?? runtime.label
        update(runtime)
        window.makeKeyAndOrderFront(nil)
        if #available(macOS 14.0, *) { NSApp.activate() }
        else { NSApp.activate(ignoringOtherApps: true) }
        switch destination {
        case .history: close()
        case .onboarding:
            note("欢迎使用 SyncClipboard")
            note("第一台设备可在本机创建同步服务。已有服务请在已配对设备上选择“添加设备”。")
            go("在本机创建同步服务", .create)
            go("加入已有服务", .join)
        case .create:
            note("标准空间支持目录和桥接。端到端加密可让服务器看不到明文，暂不支持目录、iOS 桥接和多管理员。创建后不能切换模式。")
            if runtime.state == "PlainReady" { note("将创建独立加密空间，原标准数据不会迁入。") }
            else { check("encrypted", "创建端到端加密空间（默认标准）") }
            service()
            note("以下设置仅适用于加密空间，唯一管理员必须保留口令兜底。")
            password()
            button("创建服务") { try $0.create() }
            go("返回", .onboarding)
        case .join:
            note("发现仅提供候选地址。请向管理员核对，服务身份始终使用邀请码验证。")
            input("uri", "粘贴一次性邀请码", secret: true)
            input("address", "候选地址（留空使用邀请地址）")
            button("搜索局域网服务") { $0.discover() }
            if runtime.state != "PlainReady" { check("encrypted", "旧版邀请码使用加密空间（新版自动识别）") }
            input("admin", "旧版加密邀请的管理员签名公钥（十六进制）")
            note("以下设置仅用于加密空间。密钥库不可用时请设置本机口令。")
            password()
            button("加入服务") { try $0.join() }
            go("返回", .onboarding)
        case .invite:
            note("一次性邀请码 5 分钟有效。请勿公开分享。")
            if enabled("builtin_server"), config["listen_mode"] as? String == "loopback" {
                note("当前仅允许本机访问。要连接其他设备，请先启用局域网访问。")
                go("服务设置", .service)
            }
            input("endpoint", "邀请地址 host:port（留空自动选择）", runtime.endpoint)
            button("生成一次性邀请") { $0.issue() }
        case .service:
            check("builtin", "运行内置同步服务", enabled("builtin_server"))
            service()
            button("保存服务设置") { $0.saveService() }
            go("返回设置", .settings)
        case .settings: settings(runtime)
        case .policy: request("GetPolicy") { manager, reply in try manager.policy(reply.value("Policy")) }
        case .devices: request("Devices") { manager, reply in try manager.devices(reply.value("Devices")) }
        case .vault: request("VaultInfo") { manager, reply in try manager.vault(reply.value("Vault")) }
        }
    }

    private func clear() {
        generation += 1
        busy = false
        polling = false
        invitationID = nil
        inputs.removeAll()
        switches.removeAll()
        for v in form.arrangedSubviews { form.removeArrangedSubview(v); v.removeFromSuperview() }
        scroll.contentView.scroll(to: .zero)
    }

    private func append(_ view: NSView) {
        form.addArrangedSubview(view)
        view.widthAnchor.constraint(equalTo: form.widthAnchor, constant: -12).isActive = true
        if let control = view as? NSControl { control.font = .systemFont(ofSize: 14 * scale) }
    }

    private func note(_ text: String) {
        let label = NSTextField(wrappingLabelWithString: text)
        label.lineBreakMode = .byCharWrapping
        append(label)
    }

    private func input(_ key: String, _ label: String, _ value: String = "", secret: Bool = false) {
        note(label)
        let field: NSTextField = secret ? NSSecureTextField() : NSTextField()
        field.stringValue = value
        field.setAccessibilityLabel(label)
        inputs[key] = field
        append(field)
    }

    private func check(_ key: String, _ label: String, _ on: Bool = false) {
        let control = NSButton(checkboxWithTitle: label, target: nil, action: nil)
        control.state = on ? .on : .off
        switches[key] = control
        append(control)
    }

    private func button(_ title: String, _ action: @escaping @MainActor (Manager) throws -> Void) {
        append(ActionButton(title) { [weak self] in
            guard let self, !self.busy else { return }
            do { try action(self) } catch { self.message.stringValue = error.localizedDescription }
        })
    }

    private func go(_ title: String, _ page: Page) { button(title) { $0.route(page) } }
    private func text(_ key: String) -> String { inputs[key]?.stringValue ?? "" }
    private func optional(_ key: String) -> Any { text(key).isEmpty ? NSNull() as Any : text(key) }
    private func checked(_ key: String) -> Bool { switches[key]?.state == .on }
    private func enabled(_ key: String) -> Bool { config[key] as? Bool == true }

    private func number(_ key: String, range: ClosedRange<Int> = 0...Int.max) throws -> Int {
        guard let value = Int(text(key)), range.contains(value) else { throw Failure("请核对数字和允许范围") }
        return value
    }

    private func request(_ command: Any, then: @escaping @MainActor (Manager, Reply) throws -> Void) {
        guard !busy else { return }
        busy = true
        message.stringValue = "正在处理…"
        let version = generation
        Daemon.request(command) { [weak self] result in
            guard let self, self.generation == version else { return }
            self.busy = false
            do {
                let reply = try result.get()
                self.message.stringValue = "操作完成"
                try then(self, reply)
            } catch { self.message.stringValue = error.localizedDescription }
        }
    }

    private func apply(_ command: Any, _ page: Page) { request(command) { manager, _ in manager.route(page) } }
    private func password() {
        input("password", "本机口令", secret: true)
        check("remember", "使用本机系统密钥库记忆", enabled("e2ee_remember_keystore"))
    }

    private func service() {
        check("lan", "允许可信局域网设备通过 TLS 访问", config["listen_mode"] as? String == "lan")
        input("endpoint", "服务地址 host:port（本机服务可留空）", page == .create ? "" : (config["endpoint"] as? String ?? ""))
    }

    private func serviceOptions(_ enabled: Bool) -> Fields? {
        let lan = checked("lan")
        if enabled && lan && !confirm("启用 TLS 局域网访问会开放网络监听。公共或未知网络中的其他人也能尝试连接。确认当前网络可信并继续？") {
            return nil
        }
        return ["listen_mode": lan ? "lan" : "loopback", "endpoint": optional("endpoint")]
    }

    private func saveService() {
        guard var values = serviceOptions(checked("builtin")) else { return }
        values["enabled"] = checked("builtin")
        apply(["ConfigureBuiltin": values], .service)
    }

    private func create() throws {
        let encrypted = runtime?.state == "PlainReady" || checked("encrypted")
        if encrypted && text("password").isEmpty { throw Failure("唯一管理员必须设置本机口令") }
        guard var values = serviceOptions(true) else { return }
        if encrypted {
            values["uri"] = NSNull()
            values["passphrase"] = optional("password")
            values["remember_keystore"] = checked("remember")
            apply(["VaultCreate": values], .invite)
        } else {
            values["enabled"] = true
            apply(["ConfigureBuiltin": values], .invite)
        }
    }

    private func join() throws {
        let uri = try Daemon.invitation(text("uri"), address: text("address"))
        if runtime?.state == "PlainReady" || checked("encrypted") || uri.components(separatedBy: "&").contains("mode=encrypted") {
            let args: Fields = ["uri": uri, "admin_signing_hex": optional("admin"),
                "passphrase": optional("password"), "remember_keystore": checked("remember")]
            apply(["VaultJoin": args], .history)
        } else {
            apply(["Pair": uri], .history)
        }
    }

    private func discover() {
        request("DiscoverLan") { manager, reply in
            let services: [Fields] = try reply.value("LanServices")
            let choices = NSPopUpButton()
            choices.addItem(withTitle: "选择服务地址")
            for service in services {
                guard let port = service["port"] as? Int, let addresses = service["addresses"] as? [String] else { continue }
                for ip in addresses {
                    choices.addItem(withTitle: (ip.contains(":") ? "[\(ip)]" : ip) + ":\(port)")
                }
            }
            guard choices.numberOfItems > 1 else { throw Failure("未发现局域网服务，可直接粘贴邀请码") }
            let alert = NSAlert()
            alert.messageText = "请选择已与管理员核对的地址"
            alert.accessoryView = choices
            choices.sizeToFit()
            alert.addButton(withTitle: "选择")
            alert.addButton(withTitle: "取消")
            if alert.runModal() == .alertFirstButtonReturn, choices.indexOfSelectedItem > 0 {
                manager.inputs["address"]?.stringValue = choices.titleOfSelectedItem ?? ""
            }
        }
    }

    private func issue() {
        let args: Fields = ["endpoint": text("endpoint"), "ttl_secs": 300, "alt": [String]()]
        request(["IssueInvitation": args]) { manager, reply in
            let invitation: Fields = try reply.value("Invitation")
            guard let qr = reply.qr, let id = invitation["invitation_id"] as? String, let uri = invitation["uri"] as? String else {
                throw Failure("无法生成二维码")
            }
            manager.clear()
            manager.invitationID = id
            manager.note("请在新设备上扫码或粘贴一次性邀请码。请勿公开分享。")
            let view = QRView(qr)
            manager.append(view)
            view.heightAnchor.constraint(equalToConstant: CGFloat(qr.width + 8) * 4).isActive = true
            manager.button("复制邀请码（排除剪贴板历史）") {
                $0.request(["CopyInvitation": uri]) { owner, _ in owner.message.stringValue = "已提交敏感复制请求" }
            }
            manager.button("撤销邀请") { $0.apply(["RevokeInvitation": id], .invite) }
            manager.message.stringValue = "等待新设备扫码…"
        }
    }

    private func settings(_ state: Runtime) {
        button(state.paused ? "恢复同步" : "暂停同步") { manager in
            if manager.runtime?.paused == true { manager.apply("Resume", .settings) }
            else { manager.apply(["Pause": Int64.max], .settings) }
        }
        pauseButton = form.arrangedSubviews.last as? NSButton
        go("内置服务与局域网", .service)
        if state.ready {
            go("管理设备", .devices)
            go("空间保留策略", .policy)
        }
        if state.encrypted { go("加密空间与恢复", .vault) }
        if state.state == "PlainReady" {
            for (name, destination) in [("创建独立加密空间", Page.create), ("加入加密空间", Page.join)] {
                button(name) { manager in
                    if confirm("成功后本机会停止同步标准空间并切入独立加密空间。原数据保留，界面暂不支持切回。继续？") {
                        manager.route(destination)
                    }
                }
            }
        }
        check("login", "登录系统时自动启动", SMAppService.mainApp.status == .enabled)
        switches["login"]?.target = self
        switches["login"]?.action = #selector(toggleLogin)
        if SMAppService.mainApp.status == .requiresApproval {
            button("在系统设置中批准登录项") { _ in SMAppService.openSystemSettingsLoginItems() }
        }
        input("zoom", "界面缩放（50%–200%）", String(config["ui_zoom_percent"] as? Int ?? 100))
        button("应用缩放") { manager in
            let zoom = try manager.number("zoom", range: 50...200)
            manager.request(["SetZoom": zoom]) { owner, _ in
                owner.scale = CGFloat(zoom) / 100
                for case let control as NSControl in owner.form.arrangedSubviews {
                    control.font = .systemFont(ofSize: 14 * owner.scale)
                }
            }
        }
        check("files", "自动同步剪贴板文件", enabled("file_sync_enabled"))
        input("bytes", "单个文件上限（字节）", String(config["file_sync_max_bytes"] as? Int ?? 16_777_216))
        if !state.encrypted { check("dirs", "额外同步目录（需启用文件同步）", enabled("dir_sync_enabled")) }
        check("paste", "激活历史项后自动粘贴（需系统授权）", enabled("auto_paste_enabled"))
        check("mdns", "局域网内置服务使用 mDNS 广播", enabled("lan_mdns_enabled"))
        button("保存常规设置") { manager in
            let updates: Fields = ["file_sync_enabled": manager.checked("files"),
                "dir_sync_enabled": manager.checked("dirs"), "auto_paste_enabled": manager.checked("paste"),
                "lan_mdns_enabled": manager.checked("mdns"),
                "file_sync_max_bytes": try manager.number("bytes", range: 1...Int.max),
                "ui_zoom_percent": try manager.number("zoom", range: 50...200)]
            manager.request("GetConfig") { owner, reply in
                var newest: Fields = try reply.value("Config")
                newest.merge(updates) { _, new in new }
                owner.apply(["SetConfig": newest], .settings)
            }
        }
    }

    @objc private func toggleLogin() {
        let service = SMAppService.mainApp
        do {
            if checked("login") { try service.register() } else { try service.unregister() }
            if service.status == .requiresApproval { SMAppService.openSystemSettingsLoginItems() }
        } catch { message.stringValue = error.localizedDescription }
        switches["login"]?.state = service.status == .enabled ? .on : .off
    }

    private func policy(_ data: Fields) {
        check("enabled", "启用自动清理", data["enabled"] as? Bool == true)
        for (key, label) in [("max_items", "最多保留条数"), ("retention_days", "历史保留天数"), ("trash_days", "回收站保留天数")] {
            input(key, label, String(data[key] as? Int ?? 0))
        }
        check("protect_starred", "保护星标", data["protect_starred"] as? Bool == true)
        check("protect_pinned", "保护置顶", data["protect_pinned"] as? Bool == true)
        button("保存保留策略") { manager in
            var values = data
            for key in ["enabled", "protect_starred", "protect_pinned"] { values[key] = manager.checked(key) }
            for key in ["max_items", "retention_days", "trash_days"] { values[key] = try manager.number(key) }
            if !manager.checked("enabled") || confirm("过期内容可能被永久删除，确认启用清理？") {
                manager.apply(["SetPolicy": values], .policy)
            }
        }
    }

    private func devices(_ list: [Fields]) {
        note("设备管理 · 服务未提供其他设备的实时在线状态。")
        for device in list {
            guard let id = device["device_id"] as? String else { continue }
            let local = device["current"] as? Bool == true
            let revoked = device["revoked_at_ms"] is NSNumber
            let state = revoked ? "已吊销" : local ? (runtime?.online == true ? "本机在线" : "本机离线")
                : device["approved"] as? Bool == true ? "已授权" : "待审批"
            let role = device["admin"] as? Bool == true ? " · 管理员" : ""
            note((device["name"] as? String ?? "") + " · " + state + role + "\n" + id)
            if !local && !revoked {
                button("吊销此设备") { manager in
                    if confirm("吊销后此设备将无法继续同步，是否继续？") { manager.apply(["RevokeDevice": id], .devices) }
                }
            }
        }
        go("刷新设备", .devices)
    }

    private func vault(_ data: Fields) {
        let unlocked = data["unlocked"] as? Bool == true
        let available = data["keystore_available"] as? Bool == true
        let saved = data["has_os_slot"] as? Bool == true
        note("加密空间 · 密钥代次 \(data["key_epoch"] as? Int ?? 0) · " + (unlocked ? "已解锁" : "已锁定"))
        if runtime?.state == "VaultPendingApproval" {
            note("请在管理员设备上核对标识并批准这台设备。")
            go("刷新审批状态", .history)
        }
        if data["sole_admin"] as? Bool == true {
            note("你是唯一管理员，必须保留已验证的口令兜底。系统密钥库不能替代它。")
        }
        if unlocked && data["admin"] as? Bool == true {
            for device in data["pending_devices"] as? [Fields] ?? [] {
                guard let id = device["device_id"] as? String else { continue }
                note("请核对设备 · " + (device["name"] as? String ?? "") + "\n" + id)
                button("批准此设备") { $0.apply(["VaultApprove": id], .vault) }
            }
            button("轮换空间密钥") { if confirm("确认轮换空间密钥？") { $0.apply("VaultRotate", .vault) } }
        }
        input("password", "当前本机口令", secret: true)
        if available || saved {
            check("remember", "使用系统密钥库记忆", saved && (unlocked || enabled("e2ee_remember_keystore")))
        }
        else { note("系统密钥库不可用，请保留本机口令。") }
        if unlocked {
            button("锁定加密空间") { $0.apply("LockVault", .vault) }
            if available || saved {
                button("更新密钥库设置") { manager in
                    let values: Fields = ["enabled": manager.checked("remember"), "passphrase": manager.optional("password")]
                    manager.apply(["VaultSetKeystore": values], .vault)
                }
            }
            input("next", "新口令", secret: true)
            button("修改本机口令") { manager in
                guard !manager.text("next").isEmpty else { throw Failure("请填写新口令") }
                let values: Fields = ["current": manager.optional("password"), "next": manager.text("next")]
                manager.apply(["VaultChangePassphrase": values], .vault)
            }
        } else {
            button("解锁") { manager in
                let values: Fields = ["passphrase": manager.optional("password"), "remember_keystore": manager.checked("remember")]
                manager.apply(["VaultUnlock": values], .history)
            }
        }
        note("Bech32m 恢复码仅能恢复内容密钥，不能恢复管理员签名身份。请离线保管口令和管理员身份备份。")
        if unlocked {
            button("查看内容恢复码") { manager in
                guard confirm("恢复码可以解密内容，请确认无人旁观。") else { return }
                manager.request("VaultRecoveryCode") { owner, reply in
                    let code: String = try reply.value("RecoveryCode")
                    owner.clear()
                    owner.note("Bech32m 内容恢复码不能恢复管理员签名身份，请离线保管。")
                    owner.note(code)
                    owner.go("隐藏恢复码", .vault)
                }
            }
        }
        input("code", "输入 Bech32m 内容恢复码", secret: true)
        button("恢复内容密钥") { manager in
            let values: Fields = ["code": manager.text("code"), "passphrase": manager.optional("password"),
                "remember_keystore": manager.checked("remember")]
            manager.apply(["VaultRecover": values], .vault)
        }
    }
}
