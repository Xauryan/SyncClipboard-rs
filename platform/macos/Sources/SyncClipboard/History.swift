import AppKit
import Darwin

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
            session?.report = { [weak self] message in self?.panel?.title = message }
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
        guard session != nil else {
            let alert = NSAlert()
            alert.messageText = "无法打开历史会话"
            alert.runModal()
            return
        }
        let width = min(anchor?.window?.screen?.visibleFrame.width ?? 980, max(610, 600 * scale))
        let win = HistoryPanel(contentRect: NSRect(x: 0, y: 0, width: width, height: 610),
            styleMask: [.nonactivatingPanel, .titled, .closable, .resizable], backing: .buffered, defer: false)
        win.delegate = self
        win.becomesKeyOnlyIfNeeded = true
        win.isFloatingPanel = true
        win.hidesOnDeactivate = false
        win.isReleasedWhenClosed = false
        win.title = "SyncClipboard"
        win.minSize = NSSize(width: 590, height: 380)
        let search = NSSearchField()
        search.placeholderString = "搜索剪贴板历史"
        search.font = .systemFont(ofSize: 14 * scale)
        search.delegate = self
        let table = NSTableView()
        table.headerView = nil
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
        let filters = NSSegmentedControl(labels: ["全部", "文本", "图片", "文件", "链接", "星标", "回收站", "置顶"],
            trackingMode: .selectOne, target: self, action: #selector(changeFilter(_:)))
        filters.selectedSegment = 0
        let nav = NSStackView(views: [filters, grid, ActionButton("设置") { [weak self] in self?.route(.settings) }])
        let bar = NSStackView(views: [count])
        for (i, title) in ["星标", "置顶"].enumerated() {
            let b = NSButton(title: title, target: self, action: #selector(batch(_:)))
            b.tag = i
            bar.addArrangedSubview(b)
        }
        trash.title = "移入回收站"
        purge.isHidden = true
        bar.addArrangedSubview(trash)
        bar.addArrangedSubview(purge)
        bar.addArrangedSubview(ActionButton("清空选择") { [weak self] in self?.clearSelection() })
        let stack = NSStackView(views: [banner, search, nav, bar, scroll])
        stack.orientation = .vertical
        stack.edgeInsets = NSEdgeInsets(top: 10, left: 12, bottom: 10, right: 12)
        search.widthAnchor.constraint(equalTo: stack.widthAnchor, constant: -24).isActive = true
        scroll.widthAnchor.constraint(equalTo: search.widthAnchor).isActive = true
        win.contentView = stack
        if let button = anchor, let screen = button.window?.screen, let origin = button.window?.frame.origin {
            let frame = screen.visibleFrame
            win.setFrameTopLeftPoint(NSPoint(x: max(frame.minX, min(frame.maxX - width, origin.x - width / 2)), y: frame.maxY))
        } else { win.center() }
        panel = win
        clearSelection()
        toggleGrid()
        win.orderFrontRegardless()
    }

    func hide(notify: Bool = true) {
        guard let panel else { return }
        if notify { session?.send("WindowHidden") }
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
        trash.title = filter == 6 ? "恢复" : "移入回收站"
        purge.isHidden = filter != 6
        grid.state = filter == 2 ? .on : .off
        toggleGrid()
        session?.send(["SetFilter": filters[filter]])
    }

    @objc private func toggleGrid() {
        guard let table else { return }
        columns = grid.state == .on ? 3 : 1
        for column in table.tableColumns { table.removeTableColumn(column) }
        for i in 0..<columns {
            let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier(String(i)))
            column.resizingMask = .autoresizingMask
            column.width = max(100, (panel?.frame.width ?? 600) / CGFloat(columns) - 16)
            table.addTableColumn(column)
        }
        table.rowHeight = (columns == 1 ? 56 : 154) * scale
        table.sizeToFit()
        table.reloadData()
    }

    private func clearSelection() {
        checked.removeAll()
        count.stringValue = "已选 0"
        table?.reloadData()
    }

    @objc private func toggleCheck(_ button: NSButton) {
        guard rows.indices.contains(button.tag) else { return }
        let id = rows[button.tag].itemId
        if button.state == .on { checked.insert(id) } else { checked.remove(id) }
        count.stringValue = "已选 \(checked.count)"
    }

    @objc private func batch(_ sender: NSButton) {
        let ids = Array(checked)
        guard !ids.isEmpty else { panel?.title = "请先勾选记录"; return }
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

    private func activate(_ index: Int) {
        guard rows.indices.contains(index) else { return }
        let paste: Fields = ["item_id": rows[index].itemId, "plain_text_only": NSEvent.modifierFlags.contains(.shift)]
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
                table.reloadData(forRowIndexes: IndexSet(integer: i / columns), columnIndexes: IndexSet(integer: i % columns))
            } else {
                let missing: Fields = ["item_id": thumb.itemId, "content_rev": thumb.contentRev]
                session?.send(["ThumbnailUnavailable": missing])
            }
        } else if let failure = patch.ThumbnailFailed {
            panel?.title = failure.error
        } else if let result = patch.CommandResult {
            if let error = result.error { panel?.title = error }
            else if result.handoff { hide(notify: false) }
            else if result.itemId == nil { clearSelection() }
        } else if let roster = patch.RosterChanged {
            approvals(roster.pending)
        } else if let status = patch.StatusUpdated {
            panel?.title = status.online ? "SyncClipboard" : "SyncClipboard · 离线"
        }
    }

    func numberOfRows(in tableView: NSTableView) -> Int { (rows.count + columns - 1) / columns }

    func tableView(_ tableView: NSTableView, viewFor column: NSTableColumn?, row line: Int) -> NSView? {
        guard let column, let col = Int(column.identifier.rawValue) else { return nil }
        let i = line * columns + col
        guard rows.indices.contains(i) else { return nil }
        let row = rows[i]
        let height = tableView.rowHeight
        let cell = NSTableCellView(frame: NSRect(x: 0, y: 0, width: column.width, height: height))
        let check = NSButton(checkboxWithTitle: "", target: self, action: #selector(toggleCheck(_:)))
        check.frame = NSRect(x: 3, y: (height - 20) / 2, width: 22, height: 20)
        check.state = checked.contains(row.itemId) ? .on : .off
        check.setAccessibilityLabel("勾选记录")
        check.tag = i
        cell.addSubview(check)
        let prefix = (row.pinned ? "↑ " : "") + (row.starred ? "★ " : "")
        let text = NSTextField(labelWithString: prefix + (row.title.map { $0 + " · " } ?? "") + row.preview)
        text.lineBreakMode = .byTruncatingTail
        text.font = .systemFont(ofSize: 14 * scale)
        let grid = columns > 1
        let hasImage = row.kind == "Image"
        let x: CGFloat = hasImage && !grid ? 32 + 48 * scale : 28
        text.frame = NSRect(x: x, y: grid ? 3 : (height - 22 * scale) / 2,
                            width: max(1, column.width - x - 5), height: 22 * scale)
        text.autoresizingMask = [.width]
        cell.addSubview(text)
        cell.textField = text
        if hasImage {
            let view = NSImageView(frame: NSRect(x: 26, y: grid ? 26 * scale : 2,
                width: grid ? max(1, column.width - 32) : 48 * scale, height: grid ? 118 * scale : height - 4))
            if grid { view.autoresizingMask = [.width] }
            view.imageScaling = .scaleProportionallyUpOrDown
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
