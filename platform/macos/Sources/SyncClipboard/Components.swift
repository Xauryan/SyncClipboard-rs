import AppKit

@MainActor
func symbol(_ name: String, _ title: String) -> NSImage? {
    let image = NSImage(systemSymbolName: name, accessibilityDescription: title)
    image?.isTemplate = true
    return image
}

@MainActor
extension NSButton {
    func decorate(_ name: String, title label: String, iconOnly: Bool = false) {
        title = label
        image = symbol(name, label)
        imagePosition = iconOnly && image != nil ? .imageOnly : .imageLeading
        toolTip = label
        setAccessibilityLabel(label)
        if iconOnly {
            isBordered = false
        }
    }
}

@MainActor
func roundedBox(_ color: NSColor = .controlBackgroundColor, radius: CGFloat = 10) -> NSBox {
    let box = NSBox()
    box.boxType = .custom
    box.titlePosition = .noTitle
    box.cornerRadius = radius
    box.fillColor = color
    box.borderColor = .separatorColor
    box.borderWidth = 0.5
    box.contentViewMargins = .zero
    return box
}

@MainActor
final class Feedback: NSStackView {
    enum Kind { case error, copied, batch, info }
    private let label = NSTextField(wrappingLabelWithString: "")
    private let icon = NSImageView()
    private var timeout: Task<Void, Never>?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        orientation = .horizontal
        edgeInsets = NSEdgeInsets(top: 6, left: 12, bottom: 6, right: 10)
        let close = ActionButton("关闭提示") { [weak self] in self?.dismiss() }
        close.decorate("xmark.circle.fill", title: "关闭提示", iconOnly: true)
        label.lineBreakMode = .byCharWrapping
        label.setContentHuggingPriority(.defaultLow, for: .horizontal)
        for view in [icon as NSView, label, close] { addArrangedSubview(view) }
        wantsLayer = true
        layer?.cornerRadius = 10
        isHidden = true
    }

    required init?(coder: NSCoder) { return nil }

    func show(_ text: String, _ kind: Kind = .info) {
        timeout?.cancel()
        label.stringValue = text
        let tint: NSColor = kind == .error ? .systemRed : .controlAccentColor
        icon.image = symbol(kind == .error ? "exclamationmark.triangle.fill" :
            (kind == .copied ? "doc.on.clipboard" : "checkmark.circle.fill"), text)
        icon.contentTintColor = tint
        layer?.backgroundColor = tint.withAlphaComponent(0.12).cgColor
        alphaValue = 1
        isHidden = false
        timeout = Task { @MainActor [weak self] in
            do {
                try await Task.sleep(for: .seconds(4))
                NSAnimationContext.beginGrouping()
                NSAnimationContext.current.duration = 0.18
                self?.animator().alphaValue = 0
                NSAnimationContext.endGrouping()
                try await Task.sleep(for: .milliseconds(200))
                self?.dismiss()
            } catch { /* replaced by a more recent acknowledgement */ }
        }
    }

    func dismiss() {
        timeout?.cancel()
        timeout = nil
        isHidden = true
        label.stringValue = ""
    }
}

@MainActor
final class HistoryCell: NSTableCellView {
    private let actions = NSStackView()
    private let key = NSTextField(labelWithString: "")
    private let metadata = NSTextField(labelWithString: "")
    private let check: NSButton
    private var tracking: NSTrackingArea?
    private var hovered = false
    private var modified = false
    private var multi = false

    init(row: Row, width: CGFloat, height: CGFloat, scale: CGFloat, grid: Bool,
         thumbnail: NSImage?, check: NSButton, multi: Bool,
         perform: @escaping @MainActor (String) -> Void) {
        self.check = check
        self.multi = multi
        super.init(frame: NSRect(x: 0, y: 0, width: width, height: height))
        let back = roundedBox(.controlBackgroundColor.withAlphaComponent(0.76), radius: 8)
        back.frame = bounds.insetBy(dx: 2, dy: 2)
        back.autoresizingMask = [.width, .height]
        addSubview(back)
        check.frame = NSRect(x: 8, y: grid ? height - 26 : (height - 20) / 2, width: 20, height: 20)
        let icon = NSImageView()
        let size = 48 * scale
        icon.frame = grid
            ? NSRect(x: 9, y: 29 * scale, width: max(1, width - 18), height: height - 51 * scale)
            : NSRect(x: 34, y: (height - size) / 2, width: size, height: size)
        if grid { icon.autoresizingMask = [.width] }
        icon.imageScaling = .scaleProportionallyUpOrDown
        icon.wantsLayer = true
        icon.layer?.cornerRadius = 6
        icon.layer?.masksToBounds = true
        let name = row.isTree ? "folder" : row.isLink ? "link" :
            (row.kind == "File" ? "doc" : row.kind == "Image" ? "photo" : "doc.text")
        icon.image = thumbnail ?? symbol(name, row.kind)
        if thumbnail == nil {
            icon.contentTintColor = .secondaryLabelColor
            icon.symbolConfiguration = .init(pointSize: 22 * scale, weight: .regular)
            icon.imageScaling = .scaleProportionallyDown
        }
        addSubview(icon)
        imageView = icon
        addSubview(check)

        let formatter = RelativeDateTimeFormatter()
        formatter.unitsStyle = .short
        formatter.locale = Locale(identifier: "zh_CN")
        let time = formatter.localizedString(for: Date(timeIntervalSince1970: Double(row.accessedAtMs) / 1000), relativeTo: Date())
        let sizeText = row.kind == "Text" ? "" : String(format: "%.1f MiB · ", Double(row.sizeBytes) / 1_048_576)
        metadata.stringValue = sizeText + time
        metadata.font = .monospacedDigitSystemFont(ofSize: 11 * scale, weight: .regular)
        metadata.textColor = .secondaryLabelColor
        metadata.lineBreakMode = .byTruncatingHead
        metadata.alignment = .right
        let metaWidth = min(width * (grid ? 0.64 : 0.37), metadata.intrinsicContentSize.width + 4)
        metadata.frame = NSRect(x: width - metaWidth - 12, y: height - 26 * scale, width: metaWidth, height: 18 * scale)
        metadata.autoresizingMask = [.minXMargin]
        addSubview(metadata)

        var edge = metadata.frame.minX - 4
        for (enabled, image, label) in [(row.starred, "star.fill", "星标"), (row.pinned, "pin.fill", "置顶")] where enabled {
            edge -= 17 * scale
            let mark = NSImageView(frame: NSRect(x: edge, y: height - 25 * scale, width: 14 * scale, height: 15 * scale))
            mark.autoresizingMask = [.minXMargin]
            mark.image = symbol(image, label)
            mark.contentTintColor = .controlAccentColor
            addSubview(mark)
        }
        let lines = row.preview.split(separator: "\n", maxSplits: 1, omittingEmptySubsequences: false)
        let first = lines.first.map { String($0) } ?? ""
        let title = NSTextField(labelWithString: row.title ?? first)
        title.font = .systemFont(ofSize: 13.5 * scale, weight: .semibold)
        title.lineBreakMode = row.kind == "File" ? .byTruncatingMiddle : .byTruncatingTail
        let left = grid ? 10 : 44 + size
        title.frame = NSRect(x: left, y: grid ? 5 * scale : height - 28 * scale,
            width: max(1, (grid ? width - 10 : edge) - left), height: 20 * scale)
        title.autoresizingMask = [.width]
        addSubview(title)
        textField = title
        if !grid {
            let body = row.title == nil ? lines.dropFirst().first.map { String($0) } ?? "" : row.preview
            let tags = row.tags.map { "  #" + $0 }.joined()
            let kind = row.isTree ? "文件夹" : row.isLink ? "链接" :
                (row.kind == "File" ? "文件" : row.kind == "Image" ? "图片" : "文本")
            let detail = NSTextField(wrappingLabelWithString: (body.isEmpty ? kind : body) + tags)
            detail.maximumNumberOfLines = 2
            detail.font = .systemFont(ofSize: 12.5 * scale)
            detail.textColor = .secondaryLabelColor
            detail.lineBreakMode = row.kind == "File" ? .byTruncatingMiddle : .byTruncatingTail
            detail.frame = NSRect(x: left, y: 6 * scale, width: max(1, width - left - 12), height: 32 * scale)
            detail.autoresizingMask = [.width]
            addSubview(detail)
        }

        actions.orientation = .horizontal
        actions.spacing = 6
        actions.frame = NSRect(x: width - 102, y: height - 31, width: 94, height: 26)
        actions.autoresizingMask = [.minXMargin]
        actions.wantsLayer = true
        actions.layer?.cornerRadius = 7
        for (command, icon, label) in [
            ("Activate", "doc.on.clipboard", "复制"),
            ("ToggleStar", row.starred ? "star.fill" : "star", row.starred ? "取消星标" : "星标"),
            (row.deleted ? "Restore" : "Delete", row.deleted ? "arrow.uturn.backward" : "trash", row.deleted ? "恢复" : "移入回收站")
        ] {
            let button = ActionButton(label) { perform(command) }
            button.decorate(icon, title: label, iconOnly: true)
            button.widthAnchor.constraint(equalToConstant: 26).isActive = true
            actions.addArrangedSubview(button)
        }
        addSubview(actions)
        key.frame = NSRect(x: width - 36, y: height - 30, width: 24, height: 20)
        key.autoresizingMask = [.minXMargin]
        key.alignment = .center
        key.font = .monospacedDigitSystemFont(ofSize: 13, weight: .semibold)
        key.wantsLayer = true
        key.layer?.cornerRadius = 5
        addSubview(key)
        updateAppearance()
        keycap(nil, modified: false)
    }

    required init?(coder: NSCoder) { return nil }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        updateAppearance()
    }

    private func updateAppearance() {
        effectiveAppearance.performAsCurrentDrawingAppearance {
            self.actions.layer?.backgroundColor = NSColor.controlBackgroundColor.cgColor
            self.key.layer?.backgroundColor = NSColor.controlAccentColor.withAlphaComponent(0.2).cgColor
        }
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let tracking { removeTrackingArea(tracking) }
        let area = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect],
            owner: self, userInfo: nil)
        addTrackingArea(area)
        tracking = area
        if let window {
            hovered = visibleRect.contains(convert(window.mouseLocationOutsideOfEventStream, from: nil))
            updateControls()
        }
    }

    override func mouseEntered(with event: NSEvent) { hovered = true; updateControls() }
    override func mouseExited(with event: NSEvent) { hovered = false; updateControls() }

    func keycap(_ number: Int?, modified: Bool) {
        self.modified = modified
        key.stringValue = number.map { String($0) } ?? ""
        key.isHidden = number == nil
        updateControls()
    }

    private func updateControls() {
        actions.isHidden = !hovered || modified
        metadata.isHidden = !key.isHidden || !actions.isHidden
        check.isHidden = !multi && !hovered && check.state != .on
    }
}
