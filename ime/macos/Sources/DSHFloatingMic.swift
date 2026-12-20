import AppKit

/// A borderless, non-activating image view that lets its container receive the mouse.
private final class DSHFloatingImageView: NSImageView {
    override func hitTest(_ point: NSPoint) -> NSView? { nil }
}

/// SF Symbols include uneven transparent padding (and a baseline alignment
/// rect); NSImageView then places the visible ink off-centre inside the
/// circular button. Render each symbol into a square template once, using the
/// ink bounds to centre it exactly, so the whole image can fill the button.
private enum DSHSymbolImages {
    private static var cache: [String: NSImage] = [:]

    static func image(named name: String) -> NSImage? {
        if let cached = cache[name] { return cached }
        guard let base = NSImage(systemSymbolName: name, accessibilityDescription: "DSH 语音输入") else {
            return nil
        }
        let side: CGFloat = 64
        let pixels = 128
        func render(offset: CGPoint) -> NSBitmapImageRep? {
            guard let rep = NSBitmapImageRep(
                bitmapDataPlanes: nil,
                pixelsWide: pixels,
                pixelsHigh: pixels,
                bitsPerSample: 8,
                samplesPerPixel: 4,
                hasAlpha: true,
                isPlanar: false,
                colorSpaceName: .deviceRGB,
                bytesPerRow: 0,
                bitsPerPixel: 0
            ) else { return nil }
            rep.size = NSSize(width: side, height: side)
            NSGraphicsContext.saveGraphicsState()
            NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
            NSColor.clear.setFill()
            NSRect(x: 0, y: 0, width: side, height: side).fill()
            let source = base.size
            guard source.height > 0 else {
                NSGraphicsContext.restoreGraphicsState()
                return nil
            }
            let height = side * 0.50
            let scale = height / source.height
            let drawSize = NSSize(width: source.width * scale, height: height)
            let rect = NSRect(
                x: (side - drawSize.width) / 2 + offset.x / 2,
                y: (side - drawSize.height) / 2 + offset.y / 2,
                width: drawSize.width,
                height: drawSize.height
            )
            base.draw(in: rect)
            NSGraphicsContext.restoreGraphicsState()
            return rep
        }
        guard let first = render(offset: .zero) else { return base }
        var minX = pixels
        var minY = pixels
        var maxX = -1
        var maxY = -1
        for y in 0..<pixels {
            for x in 0..<pixels {
                guard let colour = first.colorAt(x: x, y: y), colour.alphaComponent > 0.02 else { continue }
                minX = min(minX, x)
                maxX = max(maxX, x)
                minY = min(minY, y)
                maxY = max(maxY, y)
            }
        }
        guard maxX >= minX, maxY >= minY else { return base }
        let dx = CGFloat(pixels) / 2 - (CGFloat(minX) + CGFloat(maxX)) / 2
        let dy = CGFloat(pixels) / 2 - (CGFloat(minY) + CGFloat(maxY)) / 2
        guard let final = render(offset: CGPoint(x: dx, y: -dy)),
              let data = final.tiffRepresentation,
              let image = NSImage(data: data) else { return base }
        image.size = NSSize(width: side, height: side)
        image.isTemplate = true
        cache[name] = image
        return image
    }
}

/// The microphone button itself: a coloured circle whose symbol reflects the state.
final class DSHFloatingMicView: NSView {
    var state = "idle" {
        didSet { updateAppearance() }
    }
    var onClick: (() -> Void)?
    var onMenu: ((NSEvent) -> Void)?

    private let imageView = DSHFloatingImageView()
    private var dragStartMouse = NSPoint.zero
    private var dragStartOrigin = NSPoint.zero
    private var dragMoved = false

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        imageView.imageScaling = .scaleProportionallyDown
        imageView.imageAlignment = .alignCenter
        addSubview(imageView)
        imageView.frame = bounds
        updateAppearance()
    }

    required init?(coder: NSCoder) {
        nil
    }

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func layout() {
        super.layout()
        imageView.frame = bounds
    }

    private func updateAppearance() {
        let symbol: String
        let colour: NSColor
        switch state {
        case "recording":
            symbol = "stop.fill"
            colour = .systemRed
        case "preview":
            symbol = "checkmark"
            colour = .systemGreen
        case "transcribing", "preparing", "loading":
            symbol = "hourglass"
            colour = .systemGray
        default:
            symbol = "mic.fill"
            colour = .systemBlue
        }
        imageView.image = DSHSymbolImages.image(named: symbol)
        imageView.contentTintColor = .white
        layer?.backgroundColor = colour.cgColor
        layer?.cornerRadius = bounds.width / 2
        layer?.masksToBounds = true
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        layer?.cornerRadius = bounds.width / 2
        layer?.backgroundColor = {
            switch state {
            case "recording": return NSColor.systemRed.cgColor
            case "preview": return NSColor.systemGreen.cgColor
            case "transcribing", "preparing", "loading": return NSColor.systemGray.cgColor
            default: return NSColor.systemBlue.cgColor
            }
        }()
    }

    override func mouseDown(with event: NSEvent) {
        dragStartMouse = NSEvent.mouseLocation
        dragStartOrigin = window?.frame.origin ?? .zero
        dragMoved = false
    }

    override func mouseDragged(with event: NSEvent) {
        guard let window = window else { return }
        if !dragMoved {
            let now = NSEvent.mouseLocation
            let distance = hypot(now.x - dragStartMouse.x, now.y - dragStartMouse.y)
            if distance < 4 { return }
            dragMoved = true
        }
        let now = NSEvent.mouseLocation
        window.setFrameOrigin(NSPoint(
            x: dragStartOrigin.x + now.x - dragStartMouse.x,
            y: dragStartOrigin.y + now.y - dragStartMouse.y
        ))
    }

    override func mouseUp(with event: NSEvent) {
        if !dragMoved { onClick?() }
        dragMoved = false
    }

    override func rightMouseDown(with event: NSEvent) {
        onMenu?(event)
    }
}

/// The floating microphone panel.
final class DSHFloatingMic {
    private let runtime: DSHRuntime
    private let panel: NSPanel
    private let view: DSHFloatingMicView
    private var size: CGFloat
    private(set) var isVisible = true

    init(runtime: DSHRuntime, size: Int) {
        self.runtime = runtime
        self.size = CGFloat(max(20, min(64, size)))
        let frame = NSRect(x: 0, y: 0, width: self.size, height: self.size)
        self.panel = NSPanel(
            contentRect: frame,
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        self.view = DSHFloatingMicView(frame: frame)
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.level = .statusBar
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary, .ignoresCycle]
        panel.hidesOnDeactivate = false
        panel.becomesKeyOnlyIfNeeded = true
        panel.isMovableByWindowBackground = false
        panel.contentView = view
        view.onClick = { [weak runtime] in
            _ = runtime?.sendControl(["type": "toggle-dictation"])
        }
        view.onMenu = { [weak self, weak runtime] event in
            guard let self = self, let runtime = runtime else { return }
            let point = self.view.convert(event.locationInWindow, from: nil)
            let menu = runtime.buildActionMenu(includeStatus: false)
            menu.popUp(positioning: nil, at: point, in: self.view)
        }
        positionDefault()
        panel.orderFrontRegardless()
    }

    private func positionDefault() {
        guard let screen = NSScreen.screens.first else { return }
        let visible = screen.visibleFrame
        panel.setFrameOrigin(NSPoint(
            x: visible.maxX - size - 24,
            y: visible.minY + 24
        ))
    }

    func setState(_ state: String) {
        view.state = state
    }

    func setSize(_ value: Int) {
        let next = CGFloat(max(20, min(64, value)))
        guard next != size else { return }
        let centre = NSPoint(x: panel.frame.midX, y: panel.frame.midY)
        size = next
        let frame = NSRect(x: centre.x - next / 2, y: centre.y - next / 2, width: next, height: next)
        panel.setFrame(frame, display: true)
        view.frame = NSRect(x: 0, y: 0, width: next, height: next)
        view.needsLayout = true
        view.needsDisplay = true
    }

    func setVisible(_ visible: Bool) {
        isVisible = visible
        if visible { panel.orderFrontRegardless() } else { panel.orderOut(nil) }
    }

    func toggleVisibility() {
        setVisible(!isVisible)
    }

    func close() {
        panel.orderOut(nil)
    }
}
