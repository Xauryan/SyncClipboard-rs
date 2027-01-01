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

@MainActor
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

@MainActor
private final class Form: NSStackView {
    override var isFlipped: Bool { true }
}

@MainActor
final class Manager: NSObject, NSWindowDelegate, NSTextFieldDelegate {
    private let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 580, height: 640),
        styleMask: [.titled, .closable, .resizable, .miniaturizable], backing: .buffered, defer: false)
    private let form = Form()
    private var section: NSStackView?
    private let nav = NSSegmentedControl(labels: ["历史", "添加设备", "设置"], trackingMode: .selectOne,
                                         target: nil, action: nil)
    private let feedback = Feedback(frame: .zero)
    private let inline = NSTextField(wrappingLabelWithString: "")
    private var labels: [String: NSTextField] = [:]
    private var choices: NSStackView?
    private let test = EndpointTest()
    private weak var copyButton: NSButton?
    private var restoreCopy: Task<Void, Never>?
    private var countdown: Task<Void, Never>?
    private var zoomSlider: NSSlider?
    private var zoomLabel: NSTextField?
    private var serviceSaved = false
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
        window.titlebarAppearsTransparent = true
        window.backgroundColor = .windowBackgroundColor
        scroll.drawsBackground = false
        window.minSize = NSSize(width: 480, height: 420)
        window.delegate = self
        window.center()
        form.orientation = .vertical
        form.alignment = .leading
        form.spacing = 12
        scroll.hasVerticalScroller = true
        scroll.documentView = form
        form.translatesAutoresizingMaskIntoConstraints = false
        nav.target = self
        nav.action = #selector(navigate(_:))
        nav.segmentStyle = .capsule
        for (i, name) in ["clock.arrow.circlepath", "qrcode", "gearshape"].enumerated() {
            nav.setImage(symbol(name, nav.label(forSegment: i) ?? ""), forSegment: i)
        }
        inline.isHidden = true
        inline.lineBreakMode = .byCharWrapping
        inline.font = .systemFont(ofSize: 13, weight: .medium)
        banner.target = self
        banner.action = #selector(approvals)
        banner.isHidden = true
        let root = NSStackView(views: [nav, banner, inline, scroll, feedback, message])
        root.orientation = .vertical
        root.alignment = .leading
        root.edgeInsets = NSEdgeInsets(top: 16, left: 18, bottom: 12, right: 18)
        window.contentView = root
        NSLayoutConstraint.activate([
            scroll.widthAnchor.constraint(equalTo: root.widthAnchor, constant: -36),
            inline.widthAnchor.constraint(equalTo: scroll.widthAnchor),
            feedback.widthAnchor.constraint(equalTo: scroll.widthAnchor),
            message.widthAnchor.constraint(equalTo: scroll.widthAnchor),
            form.leadingAnchor.constraint(equalTo: scroll.contentView.leadingAnchor),
            form.topAnchor.constraint(equalTo: scroll.contentView.topAnchor),
            form.widthAnchor.constraint(equalTo: scroll.contentView.widthAnchor)
        ])
    }

    @objc private func navigate(_ sender: NSSegmentedControl) {
        guard !busy, (0...2).contains(sender.selectedSegment) else { return }
        let destination = [Page.history, .invite, .settings][sender.selectedSegment]
        sender.selectedSegment = page == .invite ? 1 : ([Page.onboarding, .create, .join].contains(page) ? -1 : 2)
        route(destination)
    }

    func mayLeave() -> Bool {
        guard window.isVisible, page == .service, !serviceSaved else { return true }
        let changed = checked("builtin") != enabled("builtin_server")
            || checked("lan") != (config["listen_mode"] as? String == "lan")
            || text("endpoint") != (config["endpoint"] as? String ?? "")
        return !changed || confirm("服务设置尚未保存，离开会丢失修改。继续？")
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool { mayLeave() }

    func report(_ text: String) {
        guard window.isVisible else { return }
        inline.textColor = .systemRed
        inline.stringValue = text
        inline.isHidden = false
        feedback.show(text, .error)
        message.stringValue = runtime?.label ?? ""
    }

    @objc private func approvals() { route(.vault) }

    func update(_ state: Runtime) {
        runtime = state
        if !busy && !test.isRunning { message.stringValue = state.label }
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
                } catch { self.report(error.localizedDescription) }
            }
        }
    }

    func windowWillClose(_ notification: Notification) { clear() }

    func close() { window.close() }

    func show(_ destination: Page, runtime: Runtime, config: Fields) {
        clear()
        page = destination
        nav.selectedSegment = destination == .invite ? 1 :
            ([Page.onboarding, .create, .join].contains(destination) ? -1 : 2)
        self.config = config
        scale = CGFloat(config["ui_zoom_percent"] as? Int ?? 100) / 100
        message.stringValue = runtime.error ?? runtime.label
        update(runtime)
        window.makeKeyAndOrderFront(nil)
        if #available(macOS 14.0, *) { NSApp.activate() }
        else { NSApp.activate(ignoringOtherApps: true) }
        if let error = runtime.error { report(error) }
        switch destination {
        case .history: close()
        case .onboarding:
            group("在这台 Mac 建立同步", "desktopcomputer")
            note("第一台设备选这里，无需额外服务器，手机可直接扫码连接。")
            button("建立同步") { $0.route(.create) }.keyEquivalent = "\r"
            group("加入已有设备", "qrcode.viewfinder")
            note("在另一台设备上选择「添加设备」，然后粘贴邀请码。")
            go("粘贴邀请码", .join)
        case .create:
            group("在这台 Mac 建立同步", "desktopcomputer")
            service()
            note("推荐标准同步，支持文件夹和快捷指令。端到端加密仅本人的设备可解密，暂不支持文件夹、快捷指令或多管理员。创建后无法切换。")
            if runtime.state == "PlainReady" { note("将创建独立加密空间，原标准数据不会迁入。") }
            else { check("encrypted", "端到端加密（管理员须保管口令）") }
            password()
            disclose()
            button("建立同步") { try $0.create() }.keyEquivalent = "\r"
            go("返回", .onboarding)
        case .join:
            group("加入已有设备", "qrcode.viewfinder")
            note("新版邀请会自动识别加密方式。附近设备仅提供地址，仍需邀请码验证身份。")
            input("uri", "粘贴一次性邀请码", secret: true)
            input("address", "服务器地址（留空使用邀请中的地址）")
            button("发现附近的电脑") { $0.discover() }
            let nearby = NSStackView()
            nearby.orientation = .vertical
            nearby.alignment = .leading
            choices = nearby
            append(nearby)
            if runtime.state != "PlainReady" { check("encrypted", "旧版邀请选项 · 加入加密空间") }
            input("admin", "旧版邀请的管理员公钥")
            password()
            disclose()
            button("加入") { try $0.join() }.keyEquivalent = "\r"
            go("返回", .onboarding)
        case .invite:
            group("添加设备", "qrcode")
            note("一次性邀请码 5 分钟有效。请勿公开分享。")
            if enabled("builtin_server"), config["listen_mode"] as? String == "loopback" {
                note("当前仅允许本机访问。要连接其他设备，请先启用局域网访问。")
                go("服务设置", .service)
            }
            input("endpoint", "邀请地址（留空自动获取）", runtime.endpoint)
            button("生成一次性邀请") { $0.issue() }
        case .service:
            group("服务与网络", "network")
            check("builtin", "在这台 Mac 提供同步服务", enabled("builtin_server"))
            service()
            button("测试连接") { manager in
                let endpoint = manager.inputs["endpoint"]?.stringValue ?? ""
                try manager.test.run(endpoint) { [weak manager] result, ok in
                    guard let manager, manager.inputs["endpoint"]?.stringValue == endpoint else { return }
                    manager.inline.stringValue = result
                    manager.inline.textColor = ok ? .systemGreen : .systemRed
                    manager.inline.isHidden = false
                    manager.message.stringValue = manager.runtime?.label ?? ""
                    manager.feedback.show(result, ok ? .info : .error)
                }
                manager.message.stringValue = "正在测试连接…"
            }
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
        test.cancel()
        restoreCopy?.cancel()
        restoreCopy = nil
        countdown?.cancel()
        countdown = nil
        serviceSaved = false
        section = nil
        choices = nil
        zoomSlider = nil
        zoomLabel = nil
        labels.removeAll()
        feedback.dismiss()
        inline.isHidden = true
        inline.stringValue = ""
        inputs.removeAll()
        switches.removeAll()
        for v in form.arrangedSubviews { form.removeArrangedSubview(v); v.removeFromSuperview() }
        scroll.contentView.scroll(to: .zero)
    }

    private func group(_ title: String, _ icon: String) {
        let box = roundedBox()
        let stack = NSStackView()
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 9
        stack.translatesAutoresizingMaskIntoConstraints = false
        form.addArrangedSubview(box)
        box.widthAnchor.constraint(equalTo: form.widthAnchor, constant: -12).isActive = true
        guard let content = box.contentView else { return }
        content.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: content.leadingAnchor, constant: 14),
            stack.trailingAnchor.constraint(equalTo: content.trailingAnchor, constant: -14),
            stack.topAnchor.constraint(equalTo: content.topAnchor, constant: 14),
            stack.bottomAnchor.constraint(equalTo: content.bottomAnchor, constant: -14)
        ])
        section = stack
        let heading = NSTextField(labelWithString: title)
        heading.font = .systemFont(ofSize: 15 * scale, weight: .semibold)
        let image = NSImageView()
        image.image = symbol(icon, title)
        image.contentTintColor = .controlAccentColor
        stack.addArrangedSubview(NSStackView(views: [image, heading]))
    }

    private func append(_ view: NSView) {
        let container = section ?? form
        container.addArrangedSubview(view)
        view.widthAnchor.constraint(equalTo: container.widthAnchor, constant: section == nil ? -12 : 0).isActive = true
        if let control = view as? NSControl { control.font = .systemFont(ofSize: 14 * scale) }
    }

    @discardableResult
    private func note(_ text: String) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: text)
        label.lineBreakMode = .byCharWrapping
        append(label)
        return label
    }

    private func input(_ key: String, _ label: String, _ value: String = "", secret: Bool = false) {
        labels[key] = note(label)
        let field: NSTextField = secret ? NSSecureTextField() : NSTextField()
        field.stringValue = value
        field.delegate = self
        field.setAccessibilityLabel(label)
        inputs[key] = field
        append(field)
    }

    func controlTextDidChange(_ notification: Notification) {
        inline.isHidden = true
        if page == .join { disclose() }
        if page == .service { test.cancel(); message.stringValue = runtime?.label ?? "" }
    }

    private var inviteMode: Bool? {
        let parts = text("uri").split(whereSeparator: { $0 == "?" || $0 == "&" })
        return parts.contains("v=2") ? parts.contains("mode=encrypted") : nil
    }

    @objc private func disclose() {
        let mode: Bool? = page == .join ? inviteMode : nil
        let encrypted = mode ?? (runtime?.state == "PlainReady" || checked("encrypted"))
        switches["encrypted"]?.isHidden = mode != nil
        inputs["admin"]?.isHidden = mode != nil || !encrypted
        labels["admin"]?.isHidden = mode != nil || !encrypted
        inputs["password"]?.isHidden = !encrypted
        labels["password"]?.isHidden = !encrypted
        switches["remember"]?.isHidden = !encrypted
    }

    private func check(_ key: String, _ label: String, _ on: Bool = false) {
        let control = NSButton(checkboxWithTitle: label, target: nil, action: nil)
        control.state = on ? .on : .off
        if key == "encrypted" {
            control.target = self
            control.action = #selector(disclose)
        }
        switches[key] = control
        append(control)
    }

    @discardableResult
    private func button(_ title: String, _ action: @escaping @MainActor (Manager) throws -> Void) -> ActionButton {
        let button = ActionButton(title) { [weak self] in
            guard let self, !self.busy else { return }
            do { try action(self) } catch { self.report(error.localizedDescription) }
        }
        let icons = ["服务与网络": "network", "发现附近的电脑": "magnifyingglass", "生成一次性邀请": "qrcode",
                     "锁定加密空间": "lock.fill", "管理设备": "desktopcomputer", "复制邀请码": "doc.on.clipboard",
                     "测试连接": "antenna.radiowaves.left.and.right", "保存常规设置": "checkmark.circle",
                     "保存服务设置": "checkmark.circle", "加入": "person.badge.plus", "建立同步": "arrow.triangle.2.circlepath"]
        if let name = icons[title] { button.decorate(name, title: title) }
        append(button)
        return button
    }

    private func go(_ title: String, _ page: Page) { button(title) { $0.route(page) } }
    private func text(_ key: String) -> String {
        let value = inputs[key]?.stringValue ?? ""
        return ["endpoint", "address", "uri", "admin"].contains(key) ? Daemon.compact(value) : value
    }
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
        inline.isHidden = true
        message.stringValue = "正在处理…"
        let version = generation
        Daemon.request(command) { [weak self] result in
            guard let self, self.generation == version else { return }
            self.busy = false
            do {
                let reply = try result.get()
                self.message.stringValue = "操作完成"
                try then(self, reply)
            } catch { self.report(error.localizedDescription) }
        }
    }

    private func apply(_ command: Any, _ page: Page) { request(command) { manager, _ in manager.route(page) } }
    private func password() {
        input("password", "本机口令", secret: true)
        check("remember", "本机免密解锁", enabled("e2ee_remember_keystore"))
    }

    private func service() {
        check("lan", "允许同一 Wi-Fi 下的设备连接", config["listen_mode"] as? String == "lan")
        input("endpoint", "服务器地址（如 192.168.1.10:8765，留空自动获取）", page == .create ? "" : (config["endpoint"] as? String ?? ""))
    }

    private func serviceOptions(_ enabled: Bool) -> Fields? {
        let lan = checked("lan")
        if enabled && lan && !confirm("开启后，同一网络内的设备可以连接这台 Mac。公共或未知网络中的其他人也能尝试连接。确认当前网络可信并继续？") {
            return nil
        }
        return ["listen_mode": lan ? "lan" : "loopback", "endpoint": optional("endpoint")]
    }

    private func saveService() {
        guard var values = serviceOptions(checked("builtin")) else { return }
        values["enabled"] = checked("builtin")
        request(["ConfigureBuiltin": values]) { owner, _ in
            owner.serviceSaved = true
            owner.route(.service)
        }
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
        let mode = inviteMode
        if runtime?.state == "PlainReady" && mode == false { throw Failure("请使用加密空间的邀请码") }
        if mode ?? (runtime?.state == "PlainReady" || checked("encrypted")) {
            let args: Fields = ["uri": uri, "admin_signing_hex": mode == nil ? optional("admin") : NSNull(),
                "passphrase": optional("password"), "remember_keystore": checked("remember")]
            apply(["VaultJoin": args], .history)
        } else {
            apply(["Pair": uri], .history)
        }
    }

    private func discover() {
        request("DiscoverLan") { manager, reply in
            let services: [Fields] = try reply.value("LanServices")
            guard let choices = manager.choices else { return }
            for item in choices.arrangedSubviews { choices.removeArrangedSubview(item); item.removeFromSuperview() }
            for service in services {
                guard let port = service["port"] as? Int, let addresses = service["addresses"] as? [String] else { continue }
                for ip in addresses {
                    let endpoint = (ip.contains(":") ? "[\(ip)]" : ip) + ":\(port)"
                    let button = ActionButton(endpoint) { [weak manager] in
                        manager?.inputs["address"]?.stringValue = endpoint
                    }
                    button.bezelStyle = .rounded
                    choices.addArrangedSubview(button)
                }
            }
            if choices.arrangedSubviews.isEmpty { throw Failure("未发现附近的电脑，可直接粘贴邀请码") }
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
            let expires = (invitation["expires_at_ms"] as? NSNumber)?.doubleValue ?? 0
            let timer = manager.note("")
            timer.alignment = .center
            timer.font = .monospacedDigitSystemFont(ofSize: 14, weight: .medium)
            manager.countdown = Task { @MainActor [weak manager, weak timer] in
                while manager?.invitationID == id && !Task.isCancelled {
                    let remaining = max(0, Int(ceil(expires / 1000 - Date().timeIntervalSince1970)))
                    timer?.stringValue = String(format: "还剩 %ld:%02ld 有效", remaining / 60, remaining % 60)
                    if remaining == 0 {
                        manager?.clear()
                        manager?.note("邀请已过期")
                        manager?.go("生成新邀请", .invite)
                        return
                    }
                    do { try await Task.sleep(for: .seconds(1)) } catch { return }
                }
            }
            let view = QRView(qr)
            let box = roundedBox(.white, radius: 14)
            let shadow = NSShadow()
            shadow.shadowColor = NSColor.black.withAlphaComponent(0.13)
            shadow.shadowBlurRadius = 5
            shadow.shadowOffset = NSSize(width: 0, height: -2)
            box.wantsLayer = true
            box.shadow = shadow
            manager.append(box)
            box.heightAnchor.constraint(equalToConstant: CGFloat(qr.width + 8) * 4 + 24).isActive = true
            if let content = box.contentView {
                view.translatesAutoresizingMaskIntoConstraints = false
                content.addSubview(view)
                NSLayoutConstraint.activate([
                    view.leadingAnchor.constraint(equalTo: content.leadingAnchor, constant: 12),
                    view.trailingAnchor.constraint(equalTo: content.trailingAnchor, constant: -12),
                    view.topAnchor.constraint(equalTo: content.topAnchor, constant: 12),
                    view.bottomAnchor.constraint(equalTo: content.bottomAnchor, constant: -12)
                ])
            }
            manager.copyButton = manager.button("复制邀请码") {
                $0.request(["CopyInvitation": uri]) { owner, _ in
                    owner.feedback.show("已复制邀请码 · 不进历史", .copied)
                    guard let copy = owner.copyButton else { return }
                    copy.decorate("checkmark.circle.fill", title: "已安全复制 · 不进历史")
                    copy.contentTintColor = .systemGreen
                    owner.restoreCopy?.cancel()
                    owner.restoreCopy = Task { @MainActor [weak copy] in
                        do { try await Task.sleep(for: .seconds(2)) } catch { return }
                        copy?.contentTintColor = nil
                        copy?.decorate("doc.on.clipboard", title: "复制邀请码")
                    }
                }
            }
            manager.copyButton?.keyEquivalent = "\r"
            manager.button("撤销邀请") { $0.apply(["RevokeInvitation": id], .invite) }
            manager.message.stringValue = "等待新设备扫码…"
        }
    }

    private func settings(_ state: Runtime) {
        group("同步控制", "arrow.triangle.2.circlepath")
        pauseButton = button(state.paused ? "恢复同步" : "暂停同步") { manager in
            if manager.runtime?.paused == true { manager.apply("Resume", .settings) }
            else { manager.apply(["Pause": Int64.max], .settings) }
        }
        go("服务与网络", .service)
        if state.ready {
            go("管理设备", .devices)
            go("空间保留策略", .policy)
        }
        if state.encrypted || state.state == "PlainReady" { group("隐私与加密空间", "lock.shield") }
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
        group("外观与启动", "macwindow")
        check("login", "登录系统时自动启动", SMAppService.mainApp.status == .enabled)
        switches["login"]?.target = self
        switches["login"]?.action = #selector(toggleLogin)
        if SMAppService.mainApp.status == .requiresApproval {
            button("在系统设置中批准登录项") { _ in SMAppService.openSystemSettingsLoginItems() }
        }
        let zoom = config["ui_zoom_percent"] as? Int ?? 100
        zoomLabel = note("界面缩放 · \(zoom)%")
        let slider = NSSlider(value: Double(zoom), minValue: 50, maxValue: 200,
                              target: self, action: #selector(previewZoom(_:)))
        slider.isContinuous = true
        slider.setAccessibilityLabel("界面缩放")
        zoomSlider = slider
        append(slider)
        button("应用缩放") { manager in
            let value = manager.zoom
            manager.request(["SetZoom": value]) { owner, _ in
                owner.config["ui_zoom_percent"] = value
                owner.feedback.show("已应用缩放")
            }
        }
        group("文件与剪贴板", "doc.on.clipboard")
        check("files", "自动同步剪贴板文件", enabled("file_sync_enabled"))
        let limit = (config["file_sync_max_bytes"] as? NSNumber)?.uint64Value ?? 16 * 1_048_576
        input("mib", "单个文件上限（MiB）", Self.mibText(limit))
        if !state.encrypted { check("dirs", "同时同步文件夹（需开启文件同步）", enabled("dir_sync_enabled")) }
        check("paste", "点击历史记录后自动粘贴（需系统授权）", enabled("auto_paste_enabled"))
        check("mdns", "允许同一 Wi-Fi 下的设备发现这台 Mac", enabled("lan_mdns_enabled"))
        button("保存常规设置") { manager in
            let updates: Fields = ["file_sync_enabled": manager.checked("files"),
                "dir_sync_enabled": manager.checked("dirs"), "auto_paste_enabled": manager.checked("paste"),
                "lan_mdns_enabled": manager.checked("mdns"),
                "file_sync_max_bytes": try manager.fileLimit(),
                "ui_zoom_percent": manager.zoom]
            manager.request("GetConfig") { owner, reply in
                var newest: Fields = try reply.value("Config")
                newest.merge(updates) { _, new in new }
                owner.apply(["SetConfig": newest], .settings)
            }
        }
    }

    private var zoom: Int { Int(zoomSlider?.doubleValue.rounded() ?? 100) }

    @objc private func previewZoom(_ slider: NSSlider) {
        let value = zoom
        scale = CGFloat(value) / 100
        zoomLabel?.stringValue = "界面缩放 · \(value)%"
        for case let box as NSBox in form.arrangedSubviews {
            guard let group = box.contentView?.subviews.first as? NSStackView else { continue }
            for case let control as NSControl in group.arrangedSubviews where !(control is NSSlider) {
                control.font = .systemFont(ofSize: 14 * scale)
            }
        }
    }

    private static func mibText(_ bytes: UInt64) -> String {
        let whole = bytes / 1_048_576
        let fraction = ((bytes % 1_048_576) * 10_000_000 + 524_288) / 1_048_576
        guard fraction > 0 else { return String(whole) }
        var value = String(whole) + String(format: ".%07ld", Int(fraction))
        while value.last == "0" { value.removeLast() }
        return value
    }

    private func fileLimit() throws -> UInt64 {
        let parts = text("mib").trimmingCharacters(in: .whitespacesAndNewlines)
            .split(separator: ".", omittingEmptySubsequences: false)
        let fraction = parts.count == 2 ? String(parts[1]) : ""
        guard !parts.isEmpty, parts.count <= 2, let whole = UInt64(parts[0]), whole <= UInt64.max / 1_048_576,
              fraction.count <= 7, fraction.allSatisfy({ $0.isNumber }),
              let decimal = UInt64(fraction + String(repeating: "0", count: 7 - fraction.count)) else {
            throw Failure("请填写有效的文件上限（MiB，最多 7 位小数）")
        }
        let bytes = (decimal * 1_048_576 + 5_000_000) / 10_000_000
        let (value, overflow) = (whole * 1_048_576).addingReportingOverflow(bytes)
        guard !overflow, value > 0 else { throw Failure("请核对单个文件上限和允许范围") }
        return value
    }

    @objc private func toggleLogin() {
        let service = SMAppService.mainApp
        do {
            if checked("login") { try service.register() } else { try service.unregister() }
            if service.status == .requiresApproval { SMAppService.openSystemSettingsLoginItems() }
        } catch { report(error.localizedDescription) }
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
        let version = data["key_epoch"] as? Int ?? 0
        group(unlocked ? "加密空间 · 已解锁" : "加密空间 · 已锁定", "lock.fill")
        note(version == 0 ? "等待完成密钥初始化" : "加密密钥版本 #\(version)")
        if runtime?.state == "VaultPendingApproval" {
            note("请在管理员设备上核对标识并批准这台设备。")
            go("刷新审批状态", .history)
        }
        if data["sole_admin"] as? Bool == true {
            note("你是唯一管理员。即使开启免密解锁，也请保留已验证的口令。")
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
            check("remember", "本机免密解锁", saved && (unlocked || enabled("e2ee_remember_keystore")))
        }
        else { note("本机免密解锁不可用，请保留本机口令。") }
        if unlocked {
            button("锁定加密空间") { $0.apply("LockVault", .vault) }
            if available || saved {
                button("更新免密解锁设置") { manager in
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
        note("请离线保管安全恢复码。忘记口令时可用它找回历史内容，但无法恢复管理员身份。")
        if unlocked {
            button("查看安全恢复码") { manager in
                guard confirm("恢复码可以解密内容，请确认无人旁观。") else { return }
                manager.request("VaultRecoveryCode") { owner, reply in
                    let code: String = try reply.value("RecoveryCode")
                    owner.clear()
                    owner.note("安全恢复码无法恢复管理员身份，请离线保管。")
                    owner.note(code)
                    owner.go("隐藏恢复码", .vault)
                }
            }
        }
        input("code", "输入安全恢复码", secret: true)
        button("恢复历史内容") { manager in
            let values: Fields = ["code": manager.text("code"), "passphrase": manager.optional("password"),
                "remember_keystore": manager.checked("remember")]
            manager.apply(["VaultRecover": values], .vault)
        }
    }
}
