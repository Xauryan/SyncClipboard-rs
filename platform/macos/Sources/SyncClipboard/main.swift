import AppKit
import Carbon
import Darwin

@MainActor
final class HistoryPanel: NSPanel {
    override var canBecomeKey: Bool { true }
    var handleKey: (@MainActor (NSEvent) -> Bool)?
    var modifiers: (@MainActor (NSEvent.ModifierFlags) -> Void)?

    override func sendEvent(_ event: NSEvent) {
        if event.type == .flagsChanged { flagsChanged(with: event); return }
        if event.type == .keyDown, handleKey?(event) == true { return }
        super.sendEvent(event)
    }

    override func flagsChanged(with event: NSEvent) {
        modifiers?(event.modifierFlags)
        super.flagsChanged(with: event)
    }

    override func resignKey() {
        modifiers?([])
        super.resignKey()
    }
}

@MainActor
final class MenuApp: NSObject, NSApplicationDelegate {
    private var status: NSStatusItem!
    private var hotKey: EventHotKeyRef?
    private var hotKeyHandler: EventHandlerRef?
    private var ownedDaemon: Process?
    private var terminating = false
    private var runtime: Runtime?
    private var manager: Manager?
    private var history: History?
    private var timer: Timer?
    private var refreshing = false
    private var firstLaunch = true
    private var navigation = 0
    private var navigating = false
    private var launchPage = Page.launch(CommandLine.arguments)
    private let pressure = DispatchSource.makeMemoryPressureSource(eventMask: [.warning, .critical], queue: .main)

    func applicationDidFinishLaunching(_ notification: Notification) {
        status = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        indicator("doc.on.clipboard", "正在连接后台服务…")
        status.button?.target = self
        status.button?.action = #selector(toggle)
        _ = status.button?.sendAction(on: [.leftMouseUp, .rightMouseUp])
        pressure.setEventHandler { [weak self] in
            MainActor.assumeIsolated { self?.history?.memoryPressure() }
        }
        pressure.resume()
        installHotKey()
        startHelperIfNeeded()
        refresh()
        timer = Timer.scheduledTimer(timeInterval: 2, target: self,
            selector: #selector(refresh), userInfo: nil, repeats: true)
    }

    private func installHotKey() {
        let target = GetApplicationEventTarget()
        var spec = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
        let installed = InstallEventHandler(target, { _, event, _ in
            var received = EventHotKeyID(signature: 0, id: 0)
            let result = GetEventParameter(event, EventParamName(kEventParamDirectObject),
                EventParamType(typeEventHotKeyID), nil, numericCast(MemoryLayout<EventHotKeyID>.size),
                nil, &received)
            guard result == noErr, received.signature == 0x5379436C, received.id == 1 else {
                return OSStatus(eventNotHandledErr)
            }
            DispatchQueue.main.async { (NSApp.delegate as? MenuApp)?.toggleHistory() }
            return noErr
        }, 1, &spec, nil, &hotKeyHandler)
        guard installed == noErr else {
            NSLog("SyncClipboard hotkey handler failed (%d)", installed)
            return
        }
        let key = EventHotKeyID(signature: 0x5379436C, id: 1)
        let registered = RegisterEventHotKey(UInt32(kVK_ANSI_V), UInt32(controlKey | optionKey),
            key, target, 0, &hotKey)
        if registered != noErr {
            NSLog("SyncClipboard Ctrl+Option+V unavailable (%d)", registered)
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        terminating = true
        timer?.invalidate()
        if let hotKey { UnregisterEventHotKey(hotKey) }
        if let hotKeyHandler { RemoveEventHandler(hotKeyHandler) }
        stopOwnedDaemon()
    }

    private func stopOwnedDaemon() {
        guard let daemon = ownedDaemon else { return }
        ownedDaemon = nil
        guard daemon.isRunning else { return }
        // A control request may block on a stalled daemon. Keep the same
        // bounded graceful-stop window and terminate only the Process we own.
        DispatchQueue.global(qos: .userInitiated).async {
            guard daemon.isRunning else { return }
            do { _ = try Daemon.call("Stop") }
            catch { NSLog("SyncClipboard stop: %@", error.localizedDescription) }
        }
        let deadline = Date().addingTimeInterval(1.5)
        while daemon.isRunning && Date() < deadline { Thread.sleep(forTimeInterval: 0.05) }
        if daemon.isRunning {
            daemon.terminate()
            let deadline = Date().addingTimeInterval(0.5)
            while daemon.isRunning && Date() < deadline {
                Thread.sleep(forTimeInterval: 0.05)
            }
        }
    }

    private func startHelperIfNeeded() {
        let bundle = Bundle.main.bundleURL
        guard bundle.pathExtension == "app" else { return }
        let helper = bundle.appendingPathComponent("Contents/Helpers/scd")
        guard FileManager.default.isExecutableFile(atPath: helper.path) else {
            status.button?.toolTip = "未找到可执行的 SyncClipboard 后台服务"
            return
        }
        // Probe the same per-user endpoint the UI uses. A daemon started
        // manually outside the bundle can already own it.
        Daemon.request("Ping") { [weak self] reply in
            guard let self, !self.terminating, case .failure = reply else { return }
            do {
                let daemon = Process()
                daemon.executableURL = helper
                daemon.arguments = ["daemon"]
                daemon.terminationHandler = { [weak self] process in
                    DispatchQueue.main.async { [weak self] in
                        guard let self, self.ownedDaemon === process else { return }
                        self.ownedDaemon = nil
                        if !self.terminating && process.terminationStatus != 0 {
                            self.indicator("exclamationmark.circle", "后台服务已退出，请检查设备配置")
                        }
                    }
                }
                try daemon.run()
                self.ownedDaemon = daemon
                DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(150)) { [weak self] in
                    self?.refresh()
                }
            } catch {
                self.indicator("exclamationmark.circle", "无法启动后台服务 · " + error.localizedDescription)
            }
        }
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if !flag { open(.history) }
        return true
    }

    private func indicator(_ name: String, _ text: String) {
        status.button?.image = symbol(name, text)
        status.button?.toolTip = text
    }

    private func indicate(_ state: Runtime) {
        let description = state.error ?? state.label
        if state.state == "VaultLocked" { indicator("lock.doc", state.label) }
        else if state.error != nil || state.approvals > 0 || state.state == "VaultPendingApproval" {
            indicator("exclamationmark.circle", state.approvals > 0 ? "有 \(state.approvals) 台设备等待审批 · " + description : description)
        } else if state.paused { indicator("pause.circle", description) }
        else { indicator(state.online ? "doc.on.clipboard" : "exclamationmark.circle", description) }
    }

    private func report(_ error: Error) {
        let text = error.localizedDescription
        indicator("exclamationmark.circle", text)
        history?.report(text)
        manager?.report(text)
    }

    private func update(_ state: Runtime) {
        let old = runtime?.state
        runtime = state
        indicate(state)
        history?.update(state)
        manager?.update(state)
        if !state.ready {
            if old != state.state { manager?.close() }
            history?.hide()
            history = nil
        }
        if firstLaunch {
            firstLaunch = false
            if let page = launchPage { open(page) }
            else if !state.ready { open(.onboarding) }
        } else if !navigating && !state.ready && old != state.state {
            open(.history)
        }
    }

    private var canRefresh: Bool { !terminating && !navigating && manager?.isBusy != true }

    @objc private func refresh() {
        guard canRefresh, !refreshing else { return }
        let version = navigation
        refreshing = true
        Daemon.request("Runtime") { [weak self] reply in
            guard let self else { return }
            self.refreshing = false
            // A poll sent before creation must not redirect the new invitation page.
            guard self.canRefresh, version == self.navigation else { return }
            do { self.update(try Runtime(reply.get())) }
            catch {
                if self.status.button?.toolTip != error.localizedDescription { self.report(error) }
            }
        }
    }

    private func open(_ page: Page) {
        guard manager?.mayLeave() != false else { return }
        navigating = true
        navigation += 1
        let version = navigation
        Daemon.request("Runtime") { [weak self] result in
            guard let self, !self.terminating, version == self.navigation else { return }
            do {
                let state = try Runtime(result.get())
                self.firstLaunch = false
                if self.runtime?.state != state.state {
                    self.history?.hide()
                    self.history = nil
                }
                self.runtime = state
                self.indicate(state)
                Daemon.request("GetConfig") { [weak self] reply in
                    guard let self, !self.terminating, version == self.navigation else { return }
                    self.navigating = false
                    do {
                        let config: Fields = try reply.get().value("Config")
                        self.present(page, state: state, config: config)
                    } catch { self.report(error) }
                }
            } catch {
                self.navigating = false
                self.report(error)
            }
        }
    }

    private func present(_ requested: Page, state: Runtime, config: Fields) {
        var page = requested
        if page != .settings && page != .service {
            if state.state == "Unpaired" {
                if page != .create && page != .join { page = .onboarding }
            } else if !state.ready { page = .vault }
            else if page == .onboarding { page = .history }
        }
        if page == .history {
            manager?.close()
            if history == nil {
                history = History { [weak self] page in self?.open(page) }
            }
            history?.update(state)
            history?.show(anchor: status.button, zoom: config["ui_zoom_percent"] as? Int ?? 100,
                          approvals: state.approvals)
        } else {
            history?.hide()
            if !state.ready { history = nil }
            if manager == nil { manager = Manager { [weak self] page in self?.open(page) } }
            manager?.show(page, runtime: state, config: config)
        }
    }

    func toggleHistory() {
        if history?.isVisible == true { history?.hide() }
        else { open(.history) }
    }

    @objc private func toggle() {
        guard NSApp.currentEvent?.type == .rightMouseUp else { toggleHistory(); return }
        let menu = NSMenu()
        menu.autoenablesItems = false
        let icons = ["doc.on.clipboard", "clock.arrow.circlepath", "arrow.up.circle", "arrow.down.circle",
            "pause.circle", "pause.circle", "pause.circle", "play.circle", "qrcode", "gearshape",
            "lock.shield", "lock.fill", "power"]
        func item(_ title: String, _ tag: Int, enabled: Bool = true) {
            let entry = menu.addItem(withTitle: title, action: #selector(selectItem(_:)), keyEquivalent: "")
            entry.image = symbol(icons[tag], title)
            if tag == 1 { entry.keyEquivalent = "v"; entry.keyEquivalentModifierMask = [.control, .option] }
            entry.target = self
            entry.tag = tag
            entry.isEnabled = enabled
        }
        let active = runtime?.ready == true && runtime?.paused == false
        item(runtime?.label ?? "正在连接后台服务…", 0, enabled: false)
        menu.addItem(.separator())
        item("打开历史", 1)
        item("上传当前剪贴板", 2, enabled: active)
        item("拉取并应用最新内容", 3, enabled: active && runtime?.online == true)
        if runtime?.paused == true {
            item("恢复同步", 7)
        } else {
            item("暂停 15 分钟", 4)
            item("暂停 1 小时", 5)
            item("暂停至手动恢复", 6)
        }
        menu.addItem(.separator())
        item("添加新设备", 8)
        item("设置", 9)
        if runtime?.encrypted == true {
            item("加密空间 · 待审批 \(runtime?.approvals ?? 0)", 10)
            item("锁定加密空间", 11, enabled: runtime?.state != "VaultLocked")
        }
        menu.addItem(.separator())
        item("退出", 12)
        status.menu = menu
        status.button?.performClick(nil)
        status.menu = nil
    }

    @objc private func selectItem(_ sender: NSMenuItem) {
        let request: Any
        switch sender.tag {
        case 1: open(.history); return
        case 2: request = "UploadCurrent"
        case 3: request = "PullAndApply"
        case 4, 5:
            let delay: Int64 = sender.tag == 4 ? 900_000 : 3_600_000
            request = ["Pause": Int64(Date().timeIntervalSince1970 * 1000) + delay]
        case 6: request = ["Pause": Int64.max]
        case 7: request = "Resume"
        case 8: open(.invite); return
        case 9: open(.settings); return
        case 10: open(.vault); return
        case 11: request = "LockVault"
        case 12: NSApp.terminate(nil); return
        default: return
        }
        Daemon.request(request) { [weak self] result in
            if case .failure(let error) = result { self?.report(error) }
            self?.refresh()
        }
    }
}

MainActor.assumeIsolated {
    let app = NSApplication.shared
    let delegate = MenuApp()
    app.delegate = delegate
    app.setActivationPolicy(.accessory)
    withExtendedLifetime(delegate) {
        app.run()
    }
}
