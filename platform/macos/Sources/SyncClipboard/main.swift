import AppKit
import Carbon
import Darwin

final class HistoryPanel: NSPanel {
    override var canBecomeKey: Bool { true }
}

final class MenuApp: NSObject, NSApplicationDelegate, NSWindowDelegate, NSSearchFieldDelegate,
                     NSTableViewDataSource, NSTableViewDelegate {
    private var status: NSStatusItem!
    private var hotKey: EventHotKeyRef?
    private var hotKeyHandler: EventHandlerRef?
    private var helperURL: URL?
    private var ownedDaemon: Process?
    private var terminating = false
    private var panel: NSPanel?
    private var table: NSTableView?
    private var session: Session?
    private var rows: [Row] = []
    private var revision: UInt64 = 0
    private var query: UInt64 = 0
    private var images: [[UInt8]: NSImage] = [:]
    private let pressure = DispatchSource.makeMemoryPressureSource(eventMask: [.warning, .critical], queue: .main)

    func applicationDidFinishLaunching(_ notification: Notification) {
        status = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        status.button?.image = NSImage(systemSymbolName: "doc.on.clipboard", accessibilityDescription: "剪贴板历史")
        status.button?.target = self
        status.button?.action = #selector(toggle)
        status.button?.sendAction(on: [.leftMouseUp, .rightMouseUp])
        pressure.setEventHandler { [weak self] in
            self?.images.removeAll()
            self?.session?.send("MemoryPressure")
        }
        pressure.resume()
        installHotKey()
        startHelperIfNeeded()
        if CommandLine.arguments.contains("--history") { show() }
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
        if let hotKey { UnregisterEventHotKey(hotKey) }
        if let hotKeyHandler { RemoveEventHandler(hotKeyHandler) }
        stopOwnedDaemon()
    }

    private func stopOwnedDaemon() {
        guard let daemon = ownedDaemon else { return }
        ownedDaemon = nil
        guard daemon.isRunning else { return }
        if let helper = helperURL {
            let stop = Process()
            stop.executableURL = helper
            stop.arguments = ["stop"]
            stop.standardOutput = FileHandle.nullDevice
            stop.standardError = FileHandle.nullDevice
            if (try? stop.run()) != nil {
                let deadline = Date().addingTimeInterval(1.5)
                while daemon.isRunning && Date() < deadline {
                    Thread.sleep(forTimeInterval: 0.05)
                }
                if stop.isRunning { stop.terminate() }
            }
        }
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
        helperURL = helper
        // Probe the same per-user endpoint the UI uses. A daemon started
        // manually outside the bundle can already own it.
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let probe = Process()
                probe.executableURL = helper
                probe.arguments = ["status"]
                probe.standardOutput = FileHandle.nullDevice
                probe.standardError = FileHandle.nullDevice
                try probe.run()
                probe.waitUntilExit()
                guard probe.terminationStatus != 0 else { return }
                DispatchQueue.main.async {
                    guard !self.terminating else { return }
                    do {
                        let daemon = Process()
                        daemon.executableURL = helper
                        daemon.arguments = ["daemon"]
                        daemon.terminationHandler = { process in
                            DispatchQueue.main.async {
                                if self.ownedDaemon === process { self.ownedDaemon = nil }
                                if !self.terminating && process.terminationStatus != 0 {
                                    self.status.button?.toolTip = "后台服务已退出，请检查设备配置"
                                }
                            }
                        }
                        try daemon.run()
                        self.ownedDaemon = daemon
                    } catch {
                        if !self.terminating {
                            self.status.button?.toolTip = "无法启动后台服务 · " + error.localizedDescription
                        }
                    }
                }
            } catch {
                DispatchQueue.main.async {
                    if !self.terminating {
                        self.status.button?.toolTip = "无法启动后台服务 · " + error.localizedDescription
                    }
                }
            }
        }
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if panel == nil { show() }
        return true
    }

    @objc private func toggle() {
        if NSApp.currentEvent?.type == .rightMouseUp {
            let menu = NSMenu()
            menu.addItem(withTitle: "退出", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
            status.menu = menu
            status.button?.performClick(nil)
            status.menu = nil
            return
        }
        toggleHistory()
    }

    private func toggleHistory() {
        if panel != nil { hide(); return }
        show()
    }

    private func show() {
        if let session {
            session.send("WindowShown")
            setQuery("")
        } else {
            session = Session()
            session?.receive { [weak self] patch in
                guard let self else { return }
                if let patch { self.apply(patch) }
                else {
                    self.session = nil
                    // A reopen can race the final ShouldExit of the previous session.
                    if self.panel != nil { self.hide(notify: false); self.show() }
                }
            }
        }
        guard session != nil else { NSSound.beep(); return }
        let win = HistoryPanel(contentRect: NSRect(x: 0, y: 0, width: 460, height: 540),
            styleMask: [.nonactivatingPanel, .titled, .closable, .resizable], backing: .buffered, defer: false)
        win.delegate = self
        win.becomesKeyOnlyIfNeeded = true
        win.isFloatingPanel = true
        win.hidesOnDeactivate = false
        win.isReleasedWhenClosed = false
        win.title = "SyncClipboard"

        let search = NSSearchField()
        search.placeholderString = "搜索剪贴板历史"
        search.delegate = self
        let table = NSTableView()
        let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("item"))
        column.resizingMask = .autoresizingMask
        column.width = 420
        table.addTableColumn(column)
        table.headerView = nil
        table.rowHeight = 48
        table.delegate = self
        table.dataSource = self
        table.target = self
        table.doubleAction = #selector(activate)
        let menu = NSMenu()
        for (i, label) in ["星标", "置顶", "删除"].enumerated() {
            let item = menu.addItem(withTitle: label, action: #selector(edit(_:)), keyEquivalent: "")
            item.tag = i
            item.target = self
        }
        table.menu = menu
        self.table = table
        let scroll = NSScrollView()
        scroll.documentView = table
        scroll.hasVerticalScroller = true
        let stack = NSStackView(views: [search, scroll])
        stack.orientation = .vertical
        stack.edgeInsets = NSEdgeInsets(top: 10, left: 12, bottom: 10, right: 12)
        search.widthAnchor.constraint(equalTo: stack.widthAnchor, constant: -24).isActive = true
        scroll.widthAnchor.constraint(equalTo: search.widthAnchor).isActive = true
        win.contentView = stack
        if let button = status.button, let screen = button.window?.screen, let origin = button.window?.frame.origin {
            let frame = screen.visibleFrame
            win.setFrameTopLeftPoint(NSPoint(x: max(frame.minX, min(frame.maxX - 460, origin.x - 230)), y: frame.maxY))
        } else { win.center() }
        panel = win
        win.orderFrontRegardless()
    }

    private func hide(notify: Bool = true) {
        if notify { session?.send("WindowHidden") }
        panel?.orderOut(nil)
        panel?.contentView = nil
        panel = nil
        table = nil
        rows.removeAll()
        images.removeAll()
        _ = malloc_zone_pressure_relief(nil, 0)
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool { hide(); return false }

    func controlTextDidChange(_ notification: Notification) {
        guard let field = notification.object as? NSSearchField else { return }
        setQuery(field.stringValue)
    }

    private func setQuery(_ text: String) {
        query += 1
        let action: [String: Any] = ["query_id": query, "text": text]
        session?.send(["SetQuery": action])
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy command: Selector) -> Bool {
        guard let table, !textView.hasMarkedText() else { return false }
        switch command {
        case #selector(NSResponder.insertNewline(_:)): activate()
        case #selector(NSResponder.cancelOperation(_:)): hide()
        case #selector(NSResponder.moveUp(_:)), #selector(NSResponder.moveDown(_:)):
            guard !rows.isEmpty else { return true }
            let delta = command == #selector(NSResponder.moveUp(_:)) ? -1 : 1
            let i = min(rows.count - 1, max(0, table.selectedRow + delta))
            table.selectRowIndexes(IndexSet(integer: i), byExtendingSelection: false)
            table.scrollRowToVisible(i)
        default: return false
        }
        return true
    }

    @objc private func edit(_ sender: NSMenuItem) {
        guard let index = table?.clickedRow, rows.indices.contains(index) else { return }
        let command = ["ToggleStar", "TogglePin", "Delete"][sender.tag]
        session?.send([command: rows[index].itemId])
    }

    @objc private func activate() {
        guard let index = table?.selectedRow, rows.indices.contains(index) else { return }
        let paste: [String: Any] = ["item_id": rows[index].itemId, "plain_text_only": NSEvent.modifierFlags.contains(.shift)]
        session?.send(["CloseRequested": ["handoff_paste": paste]])
    }

    private func apply(_ patch: Patch) {
        guard let table else { return }
        if let snapshot = patch.ResetSnapshot {
            rows = snapshot.rows
            revision = snapshot.revision
            images.removeAll()
            table.reloadData()
            if !rows.isEmpty { table.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false) }
        } else if let batch = patch.ApplyPatch {
            guard batch.baseRevision == revision else { session?.send("RevisionMismatch"); return }
            revision = batch.newRevision
            for op in batch.ops { rows.append(contentsOf: op.Append.rows) }
            table.reloadData()
        } else if let thumb = patch.ThumbnailReady,
                  let i = rows.firstIndex(where: { $0.itemId == thumb.itemId && $0.recordRev == thumb.contentRev }) {
            if let image = NSImage(contentsOfFile: thumb.path) {
                images[thumb.itemId] = image
                table.reloadData(forRowIndexes: IndexSet(integer: i), columnIndexes: IndexSet(integer: 0))
            } else {
                let missing: [String: Any] = ["item_id": thumb.itemId, "content_rev": thumb.contentRev]
                session?.send(["ThumbnailUnavailable": missing])
            }
        } else if let failure = patch.ThumbnailFailed {
            panel?.title = failure.error
        } else if let result = patch.CommandResult {
            if let error = result.error { panel?.title = error }
            else if result.handoff { hide(notify: false) }
        } else if let status = patch.StatusUpdated {
            panel?.title = status.online ? "SyncClipboard" : "SyncClipboard · 离线"
        }
    }

    func numberOfRows(in tableView: NSTableView) -> Int { rows.count }

    func tableView(_ tableView: NSTableView, viewFor column: NSTableColumn?, row i: Int) -> NSView? {
        let row = rows[i]
        let cell = NSTableCellView()
        let text = NSTextField(labelWithString: (row.pinned ? "↑ " : "") + (row.starred ? "★ " : "") +
            (row.title.map { $0 + " · " } ?? "") + row.preview)
        text.lineBreakMode = .byTruncatingTail
        let hasImage = row.kind == "Image"
        let x: CGFloat = hasImage ? 60 : 6
        cell.frame = NSRect(x: 0, y: 0, width: column?.width ?? 420, height: 48)
        text.frame = NSRect(x: x, y: 14, width: max(1, cell.bounds.width - x - 6), height: 20)
        text.autoresizingMask = [.width]
        cell.addSubview(text)
        cell.textField = text
        if hasImage {
            let view = NSImageView(frame: NSRect(x: 4, y: 2, width: 48, height: 44))
            view.image = images[row.itemId]
            if view.image == nil { session?.send(["RequestThumbnails": [row.itemId]]) }
            cell.addSubview(view)
            cell.imageView = view
        }
        if i + 12 == rows.count || i + 1 == rows.count {
            session?.send(["ViewportChanged": ["first_index": i, "visible_count": 1]])
        }
        return cell
    }
}

let app = NSApplication.shared
let delegate = MenuApp()
app.delegate = delegate
app.setActivationPolicy(.accessory)
app.run()
