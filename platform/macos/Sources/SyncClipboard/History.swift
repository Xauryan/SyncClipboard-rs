import AppKit
import Darwin
import Carbon

@MainActor
final class History: NSObject, NSWindowDelegate, NSSearchFieldDelegate, NSTableViewDataSource, NSTableViewDelegate {
    private let route: @MainActor (Page) -> Void
    private var panel: HistoryPanel?
    private var table: NSTableView?
    private var session: Session?
    private var rows: [Row] = []
    private var revision: UInt64 = 0
    private var query: UInt64 = 0
    private var images: [[UInt8]: NSImage] = [:]
    private var checked = Set<[UInt8]>()
    private let count = NSTextField(labelWithString: "")
    private let banner = NSButton(title: "", target: nil, action: nil)
    private let grid = NSButton(title: "网格", target: nil, action: nil)
    private let trash = NSButton(title: "移入回收站", target: nil, action: nil)
    private let purge = NSButton(title: "永久删除", target: nil, action: nil)
    private var bar: NSStackView?
    private var empty: NSStackView?
    private let emptyTitle = NSTextField(labelWithString: "暂无剪贴板记录")
    private let emptyHint = NSTextField(labelWithString: "复制文字或图片后，记录将出现在这里")
    private weak var searchField: NSSearchField?
    private var modified = false
    private let feedback = Feedback(frame: .zero)
    private let stateLabel = NSTextField(labelWithString: "")
    private let stateDot = NSTextField(labelWithString: "●")
    private var runtime: Runtime?
    private var columns = 1
    private var filter = 0
    private var scale: CGFloat = 1
    private var pending = 0
    private var anchor: NSButton?
    var isVisible: Bool { panel != nil }

    init(route: @escaping @MainActor (Page) -> Void) {
        self.route = route
        super.init()
        grid.setButtonType(.toggle)
        grid.target = self
        grid.action = #selector(toggleGrid)
        banner.target = self
        banner.action = #selector(approve)
        for button in [trash, purge] {
            button.target = self
            button.action = #selector(batch(_:))
        }
        trash.tag = 2
        purge.tag = 3
    }

    func report(_ message: String) {
        if isVisible { feedback.show(message, .error) }
    }

    func update(_ state: Runtime) {
        if let error = state.error, error != runtime?.error { report(error) }
        runtime = state
        stateLabel.stringValue = state.label
        stateDot.textColor = state.error != nil ? .systemRed : state.paused ? .systemOrange : state.online ? .systemGreen : .secondaryLabelColor
        approvals(state.approvals)
    }

    func approvals(_ value: Int) {
        pending = value
        banner.title = "有 \(value) 台新设备等待审批 · 查看"
        banner.isHidden = value == 0
    }

    @objc private func approve() { route(.vault) }

    func memoryPressure() {
        images.removeAll()
        session?.send("MemoryPressure")
    }

    func show(anchor: NSButton?, zoom: Int, approvals: Int) {
        if let panel {
            panel.orderFrontRegardless()
            return
        }
        self.anchor = anchor
        self.approvals(approvals)
        scale = CGFloat(zoom) / 100
        filter = 0
        grid.state = .off
        if let session {
            session.send("WindowShown")
            setQuery("")
            session.send(["SetFilter": Fields()])
        } else {
            session = Session()
            session?.report = { [weak self] message in self?.report(message) }
            session?.receive { [weak self] patch in
                guard let self else { return }
                if let patch { self.apply(patch) }
                else {
                    self.session = nil
                    if self.isVisible {
                        self.hide(notify: false)
                        self.show(anchor: self.anchor, zoom: zoom, approvals: self.pending)
                    }
                }
            }
        }
        let width = min(anchor?.window?.screen?.visibleFrame.width ?? 980, max(610, 600 * scale))
        let win = HistoryPanel(contentRect: NSRect(x: 0, y: 0, width: width, height: 610),
            styleMask: [.nonactivatingPanel, .titled, .closable, .resizable], backing: .buffered, defer: false)
        win.delegate = self
        win.becomesKeyOnlyIfNeeded = false
        win.styleMask.insert(.fullSizeContentView)
        win.titlebarAppearsTransparent = true
        win.titleVisibility = .hidden
        win.backgroundColor = .clear
        win.isOpaque = false
        win.handleKey = { [weak self] event in self?.key(event) ?? false }
        win.modifiers = { [weak self] flags in
            self?.modified = !flags.intersection([.command, .option]).isEmpty
            self?.refreshKeycaps()
        }
        win.isFloatingPanel = true
        win.hidesOnDeactivate = false
        win.isReleasedWhenClosed = false
        win.title = "SyncClipboard"
        win.minSize = NSSize(width: 590, height: 380)
        let search = NSSearchField()
        search.placeholderString = "搜索剪贴板历史"
        search.font = .systemFont(ofSize: 14 * scale)
        search.delegate = self
        searchField = search
        let table = NSTableView()
        table.headerView = nil
        table.backgroundColor = .clear
        table.selectionHighlightStyle = .regular
        table.intercellSpacing = NSSize(width: 4, height: 2)
        table.columnAutoresizingStyle = .uniformColumnAutoresizingStyle
        table.delegate = self
        table.dataSource = self
        table.target = self
        table.doubleAction = #selector(activateClicked)
        let menu = NSMenu()
        for (i, label) in ["切换星标", "切换置顶", "删除或恢复"].enumerated() {
            let item = menu.addItem(withTitle: label, action: #selector(edit(_:)), keyEquivalent: "")
            item.tag = i
            item.target = self
        }
        table.menu = menu
        self.table = table
        let scroll = NSScrollView()
        scroll.documentView = table
        scroll.hasVerticalScroller = true
        scroll.drawsBackground = false
        scroll.contentView.postsBoundsChangedNotifications = true
        NotificationCenter.default.addObserver(self, selector: #selector(scrolled(_:)),
            name: NSView.boundsDidChangeNotification, object: scroll.contentView)
        let illustration = NSImageView()
        illustration.image = symbol("doc.on.clipboard", "剪贴板")
        illustration.symbolConfiguration = .init(pointSize: 32, weight: .regular)
        illustration.contentTintColor = .secondaryLabelColor
        emptyTitle.font = .systemFont(ofSize: 16, weight: .semibold)
        emptyHint.textColor = .secondaryLabelColor
        let blank = NSStackView(views: [illustration, emptyTitle, emptyHint])
        blank.orientation = .vertical
        blank.translatesAutoresizingMaskIntoConstraints = false
        empty = blank
        let filters = NSSegmentedControl(labels: ["全部", "文本", "图片", "文件", "链接", "星标", "回收站", "置顶"],
            trackingMode: .selectOne, target: self, action: #selector(changeFilter(_:)))
        filters.selectedSegment = 0
        filters.segmentStyle = .capsule
        filters.controlSize = .small
        let invite = ActionButton("添加设备") { [weak self] in self?.route(.invite) }
        invite.decorate("qrcode", title: "添加设备", iconOnly: true)
        let settings = ActionButton("设置") { [weak self] in self?.route(.settings) }
        settings.decorate("gearshape", title: "设置", iconOnly: true)
        let nav = NSStackView(views: [filters, grid, invite, settings])
        let bar = NSStackView(views: [count])
        self.bar = bar
        for (i, title) in ["星标", "置顶"].enumerated() {
            let b = NSButton(title: title, target: self, action: #selector(batch(_:)))
            b.decorate(i == 0 ? "star" : "pin", title: title)
            b.tag = i
            bar.addArrangedSubview(b)
        }
        trash.decorate("trash", title: "移入回收站")
        purge.decorate("trash.slash", title: "永久删除")
        purge.isHidden = true
        bar.addArrangedSubview(trash)
        bar.addArrangedSubview(purge)
        bar.addArrangedSubview(ActionButton("清空选择") { [weak self] in self?.clearSelection() })
        let shortcut = NSTextField(labelWithString: "↑↓ 选择   ⏎ 粘贴   ⇧⏎ 纯文本   ⎋ 关闭")
        shortcut.textColor = .secondaryLabelColor
        shortcut.font = .systemFont(ofSize: 11)
        stateLabel.font = .systemFont(ofSize: 12)
        stateLabel.setContentHuggingPriority(.defaultLow, for: .horizontal)
        let footer = NSStackView(views: [stateDot, stateLabel, shortcut])
        footer.heightAnchor.constraint(equalToConstant: 28).isActive = true
        let stack = NSStackView(views: [banner, search, nav, bar, scroll, feedback, footer])
        stack.orientation = .vertical
        stack.edgeInsets = NSEdgeInsets(top: 32, left: 12, bottom: 10, right: 12)
        search.widthAnchor.constraint(equalTo: stack.widthAnchor, constant: -24).isActive = true
        scroll.widthAnchor.constraint(equalTo: search.widthAnchor).isActive = true
        let material = NSVisualEffectView()
        material.material = .popover
        material.blendingMode = .behindWindow
        material.state = .active
        win.contentView = material
        stack.translatesAutoresizingMaskIntoConstraints = false
        material.addSubview(stack)
        material.addSubview(blank)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: material.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: material.trailingAnchor),
            stack.topAnchor.constraint(equalTo: material.topAnchor),
            stack.bottomAnchor.constraint(equalTo: material.bottomAnchor),
            footer.widthAnchor.constraint(equalTo: search.widthAnchor),
            feedback.widthAnchor.constraint(equalTo: search.widthAnchor),
            blank.centerXAnchor.constraint(equalTo: scroll.centerXAnchor),
            blank.centerYAnchor.constraint(equalTo: scroll.centerYAnchor)
        ])
        if let button = anchor, let screen = button.window?.screen, let origin = button.window?.frame.origin {
            let frame = screen.visibleFrame
            win.setFrameTopLeftPoint(NSPoint(x: max(frame.minX, min(frame.maxX - width, origin.x - width / 2)), y: frame.maxY))
        } else { win.center() }
        panel = win
        clearSelection()
        toggleGrid()
        win.makeKeyAndOrderFront(nil)
        win.makeFirstResponder(search)
        modified = !NSEvent.modifierFlags.intersection([.command, .option]).isEmpty
        if session == nil { report("无法打开历史会话，请重新打开历史") }
        else if let error = runtime?.error { report(error) }
    }

    func hide(notify: Bool = true) {
        guard let panel else { return }
        if notify { session?.send("WindowHidden") }
        NotificationCenter.default.removeObserver(self, name: NSView.boundsDidChangeNotification, object: nil)
        feedback.dismiss()
        bar = nil
        searchField = nil
        empty = nil
        modified = false
        panel.orderOut(nil)
        panel.contentView = nil
        self.panel = nil
        table = nil
        rows.removeAll()
        checked.removeAll()
        images.removeAll()
        _ = malloc_zone_pressure_relief(nil, 0)
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool { hide(); return false }

    func controlTextDidChange(_ notification: Notification) {
        guard let field = notification.object as? NSSearchField else { return }
        clearSelection()
        setQuery(field.stringValue)
    }

    private func setQuery(_ text: String) {
        query += 1
        let action: Fields = ["query_id": query, "text": text]
        session?.send(["SetQuery": action])
    }

    private func visibleItems() -> Range<Int> {
        guard let table else { return 0..<0 }
        let range = table.rows(in: table.visibleRect)
        guard range.length > 0, range.location != NSNotFound else { return 0..<0 }
        // Keep shortcut numbering aligned with the fully visible badges.
        let bounds = table.visibleRect
        var start = range.location
        var end = NSMaxRange(range)
        if table.rect(ofRow: start).minY + 10 < bounds.minY { start += 1 }
        if end > start && table.rect(ofRow: end - 1).minY + 30 > bounds.maxY { end -= 1 }
        let first = min(rows.count, start * columns)
        return first..<min(rows.count, end * columns, first + 9)
    }

    private func keyNumber(_ index: Int) -> Int? {
        guard modified else { return nil }
        let range = visibleItems()
        return range.contains(index) ? index - range.lowerBound + 1 : nil
    }

    @objc private func scrolled(_ notification: Notification) {
        if modified { refreshKeycaps() }
    }

    private func refreshKeycaps() {
        guard let table else { return }
        let range = table.rows(in: table.visibleRect)
        guard range.length > 0, range.location != NSNotFound else { return }
        for line in range.location..<NSMaxRange(range) {
            for col in 0..<table.numberOfColumns {
                let cell = table.view(atColumn: col, row: line, makeIfNecessary: false) as? HistoryCell
                cell?.keycap(keyNumber(line * columns + col), modified: modified)
            }
        }
    }

    private func key(_ event: NSEvent) -> Bool {
        guard let table, (panel?.firstResponder as? NSTextView)?.hasMarkedText() != true else { return false }
        let code = Int(event.keyCode)
        let flags = event.modifierFlags
        if !flags.intersection([.command, .option]).isEmpty,
           let digit = [kVK_ANSI_1, kVK_ANSI_2, kVK_ANSI_3, kVK_ANSI_4, kVK_ANSI_5,
                        kVK_ANSI_6, kVK_ANSI_7, kVK_ANSI_8, kVK_ANSI_9].firstIndex(of: code) {
            let visible = visibleItems()
            if digit < visible.count && !event.isARepeat { activate(visible.lowerBound + digit) }
            return true
        }
        switch code {
        case kVK_Escape: hide()
        case kVK_Return, kVK_ANSI_KeypadEnter:
            if !event.isARepeat { activate(max(0, table.selectedRow) * columns, plain: flags.contains(.shift)) }
        case kVK_UpArrow, kVK_DownArrow:
            guard !rows.isEmpty else { return true }
            let delta = code == kVK_UpArrow ? -1 : 1
            let index = min(numberOfRows(in: table) - 1, max(0, table.selectedRow + delta))
            table.selectRowIndexes(IndexSet(integer: index), byExtendingSelection: false)
            table.scrollRowToVisible(index)
        default: return false
        }
        return true
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy command: Selector) -> Bool {
        guard let table, !textView.hasMarkedText() else { return false }
        switch command {
        case #selector(NSResponder.insertNewline(_:)): activate(table.selectedRow * columns)
        case #selector(NSResponder.cancelOperation(_:)): hide()
        case #selector(NSResponder.moveUp(_:)), #selector(NSResponder.moveDown(_:)):
            guard !rows.isEmpty else { return true }
            let delta = command == #selector(NSResponder.moveUp(_:)) ? -1 : 1
            let i = min(numberOfRows(in: table) - 1, max(0, table.selectedRow + delta))
            table.selectRowIndexes(IndexSet(integer: i), byExtendingSelection: false)
            table.scrollRowToVisible(i)
        default: return false
        }
        return true
    }

    @objc private func changeFilter(_ sender: NSSegmentedControl) {
        filter = sender.selectedSegment
        let filters: [Fields] = [[:], ["kind": "Text"], ["kind": "Image"], ["kind": "File"],
            ["link_only": true], ["starred": true], ["deleted": true], ["pinned": true]]
        guard filters.indices.contains(filter) else { return }
        clearSelection()
        trash.decorate(filter == 6 ? "arrow.uturn.backward" : "trash", title: filter == 6 ? "恢复" : "移入回收站")
        purge.isHidden = filter != 6
        grid.state = filter == 2 ? .on : .off
        toggleGrid()
        session?.send(["SetFilter": filters[filter]])
    }

    @objc private func toggleGrid() {
        guard let table else { return }
        columns = grid.state == .on ? 3 : 1
        grid.decorate(columns == 1 ? "square.grid.2x2" : "list.bullet", title: columns == 1 ? "网格" : "列表", iconOnly: true)
        for column in table.tableColumns { table.removeTableColumn(column) }
        for i in 0..<columns {
            let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier(String(i)))
            column.resizingMask = .autoresizingMask
            column.width = max(100, (panel?.frame.width ?? 600) / CGFloat(columns) - 16)
            table.addTableColumn(column)
        }
        table.rowHeight = (columns == 1 ? 68 : 154) * scale
        table.sizeToFit()
        table.reloadData()
    }

    private func clearSelection() {
        checked.removeAll()
        bar?.isHidden = true
        count.stringValue = "已选 0"
        table?.reloadData()
    }

    @objc private func toggleCheck(_ button: NSButton) {
        guard rows.indices.contains(button.tag) else { return }
        let id = rows[button.tag].itemId
        if button.state == .on { checked.insert(id) } else { checked.remove(id) }
        count.stringValue = "已选 \(checked.count)"
        if bar?.isHidden != checked.isEmpty {
            bar?.isHidden = checked.isEmpty
            table?.reloadData()
        }
    }

    @objc private func batch(_ sender: NSButton) {
        let ids = Array(checked)
        guard !ids.isEmpty else { report("请先勾选记录"); return }
        switch sender.tag {
        case 0: session?.send(["BatchStar": [ids as Any, true]])
        case 1: session?.send(["BatchPin": [ids as Any, true]])
        case 2: session?.send(["BatchDelete": [ids as Any, filter != 6]])
        case 3:
            if confirm("永久删除所有勾选的记录？其他设备也会收到删除通知，此操作无法撤销。") {
                session?.send(["BatchPurge": ids])
            }
        default: break
        }
    }

    private var clicked: Int {
        guard let table, table.clickedRow >= 0, table.clickedColumn >= 0 else { return -1 }
        return table.clickedRow * columns + table.clickedColumn
    }

    @objc private func edit(_ sender: NSMenuItem) {
        let index = clicked
        guard rows.indices.contains(index) else { return }
        let command = ["ToggleStar", "TogglePin", rows[index].deleted ? "Restore" : "Delete"][sender.tag]
        session?.send([command: rows[index].itemId])
    }

    @objc private func activateClicked() { activate(clicked) }

    private func activate(_ index: Int, plain: Bool? = nil) {
        guard rows.indices.contains(index) else { return }
        let paste: Fields = ["item_id": rows[index].itemId, "plain_text_only": plain ?? NSEvent.modifierFlags.contains(.shift)]
        session?.send(["CloseRequested": ["handoff_paste": paste]])
    }

    private func apply(_ patch: Patch) {
        guard let table else { return }
        defer {
            if let empty {
                empty.isHidden = !rows.isEmpty
                let filtered = filter != 0 || searchField?.stringValue.isEmpty == false
                emptyTitle.stringValue = filtered ? "未找到匹配记录" : "暂无剪贴板记录"
                emptyHint.stringValue = filtered ? "试试其他关键词，或切换到「全部」" : "复制文字或图片后，记录将出现在这里"
            }
            if modified { refreshKeycaps() }
        }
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
                table.reloadData(forRowIndexes: IndexSet(integer: i / columns), columnIndexes: IndexSet(integer: i % columns))
            } else {
                let missing: Fields = ["item_id": thumb.itemId, "content_rev": thumb.contentRev]
                session?.send(["ThumbnailUnavailable": missing])
            }
        } else if let failure = patch.ThumbnailFailed {
            report(failure.error)
        } else if let result = patch.CommandResult {
            if let error = result.error { report(error) }
            else if result.handoff { hide(notify: false) }
            else if result.copied == true { feedback.show("已复制到剪贴板", .copied) }
            else if result.itemId == nil { clearSelection(); feedback.show("已完成批量操作", .batch) }
        } else if let roster = patch.RosterChanged {
            approvals(roster.pending)
        } else if let status = patch.StatusUpdated {
            if runtime?.paused != true && runtime?.error == nil {
                stateLabel.stringValue = status.online ? "已连接" : "离线"
                stateDot.textColor = status.online ? .systemGreen : .secondaryLabelColor
            }
        }
    }

    func numberOfRows(in tableView: NSTableView) -> Int { (rows.count + columns - 1) / columns }

    func tableView(_ tableView: NSTableView, viewFor column: NSTableColumn?, row line: Int) -> NSView? {
        guard let column, let col = Int(column.identifier.rawValue) else { return nil }
        let i = line * columns + col
        guard rows.indices.contains(i) else { return nil }
        let row = rows[i]
        let check = NSButton(checkboxWithTitle: "", target: self, action: #selector(toggleCheck(_:)))
        check.state = checked.contains(row.itemId) ? .on : .off
        check.setAccessibilityLabel("勾选记录")
        check.tag = i
        let id = row.itemId
        if row.kind == "Image", images[id] == nil { session?.send(["RequestThumbnails": [id]]) }
        let cell = HistoryCell(row: row, width: column.width, height: tableView.rowHeight, scale: scale,
            grid: columns > 1, thumbnail: images[id], check: check, multi: !checked.isEmpty) { [weak self] command in
                if command == "Activate" {
                    let copy: Fields = ["item_id": id, "plain_text_only": false]
                    self?.session?.send(["Activate": copy])
                } else { self?.session?.send([command: id]) }
            }
        cell.keycap(keyNumber(i), modified: modified)
        if i + 12 == rows.count || i + 1 == rows.count {
            session?.send(["ViewportChanged": ["first_index": i, "visible_count": 1]])
        }
        return cell
    }
}
