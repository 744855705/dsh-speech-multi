import AppKit
import CoreGraphics

/// Canonical floating-mic palette mirrored from `ime/shared/ui-spec.json`.
///
/// The three platforms share this table: a rounded square (28% corner radius),
/// a white microphone, and a white badge with a state mark. No SF Symbols and no
/// system colours are used, so macOS matches the Windows and Linux overlays.
private struct DSHMicStyle {
    enum Badge {
        case none
        case stop
        case ellipsis
        case check
        case exclamation
        case slash
    }

    let background: UInt32
    let opacity: CGFloat
    let hoverOpacity: CGFloat
    let badge: Badge

    static func forState(_ state: String) -> DSHMicStyle {
        switch state {
        case "recording":
            return DSHMicStyle(background: 0xCF222E, opacity: 0.96, hoverOpacity: 1.0, badge: .stop)
        case "transcribing", "preparing", "loading":
            return DSHMicStyle(background: 0x6E7781, opacity: 0.92, hoverOpacity: 1.0, badge: .ellipsis)
        case "preview":
            return DSHMicStyle(background: 0x1A7F37, opacity: 0.96, hoverOpacity: 1.0, badge: .check)
        case "error":
            return DSHMicStyle(background: 0xD97706, opacity: 0.96, hoverOpacity: 1.0, badge: .exclamation)
        case "disconnected":
            return DSHMicStyle(background: 0x57606A, opacity: 0.55, hoverOpacity: 0.75, badge: .slash)
        default:
            return DSHMicStyle(background: 0x1F6FEB, opacity: 0.90, hoverOpacity: 1.0, badge: .none)
        }
    }
}

private extension NSColor {
    convenience init(hex: UInt32, alpha: CGFloat) {
        self.init(
            srgbRed: CGFloat((hex >> 16) & 0xFF) / 255,
            green: CGFloat((hex >> 8) & 0xFF) / 255,
            blue: CGFloat(hex & 0xFF) / 255,
            alpha: alpha
        )
    }
}

/// The microphone button itself: a vector-drawn rounded square whose colour and
/// badge reflect the runtime state. Dragging moves the panel; a click toggles
/// dictation unless the helper is disconnected.
final class DSHFloatingMicView: NSView {
    var state = "idle" {
        didSet { needsDisplay = true }
    }
    var onClick: (() -> Void)?
    var onMenu: ((NSEvent) -> Void)?
    /// Called with the panel origin once a drag has ended.
    var onDragEnd: (() -> Void)?

    private var dragStartMouse = NSPoint.zero
    private var dragStartOrigin = NSPoint.zero
    private var dragMoved = false
    private var hovered = false
    private var trackingArea: NSTrackingArea?

    // AppKit's default bottom-left origin is what every drawing below assumes:
    // `rect.minY` is the bottom edge, which is where the status badge belongs.
    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = false
    }

    required init?(coder: NSCoder) {
        nil
    }

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let trackingArea = trackingArea { removeTrackingArea(trackingArea) }
        let area = NSTrackingArea(
            rect: bounds,
            options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect],
            owner: self,
            userInfo: nil
        )
        addTrackingArea(area)
        trackingArea = area
    }

    override func resetCursorRects() {
        addCursorRect(bounds, cursor: .pointingHand)
    }

    override func mouseEntered(with event: NSEvent) {
        hovered = true
        needsDisplay = true
    }

    override func mouseExited(with event: NSEvent) {
        hovered = false
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        let side = min(bounds.width, bounds.height)
        let rect = NSRect(
            x: (bounds.width - side) / 2,
            y: (bounds.height - side) / 2,
            width: side,
            height: side
        )
        let style = DSHMicStyle.forState(state)
        let alpha = hovered ? style.hoverOpacity : style.opacity
        let radius = side * 0.28
        NSColor(hex: style.background, alpha: alpha).setFill()
        NSBezierPath(roundedRect: rect, xRadius: radius, yRadius: radius).fill()
        drawMicrophone(in: rect)
        drawBadge(style.badge, in: rect)
    }

    private func drawMicrophone(in rect: NSRect) {
        let side = rect.width
        let white = NSColor(hex: 0xFFFFFF, alpha: 1)
        white.setFill()
        white.setStroke()
        let bodyWidth = side * 0.22
        let bodyHeight = bodyWidth * 1.5
        let bodyRect = NSRect(
            x: rect.midX - bodyWidth / 2,
            // Bottom-left origin: +y is up, so the capsule has to move up into
            // the cradle instead of down through the arc's bottom.
            y: rect.midY - bodyHeight / 2 + side * 0.05,
            width: bodyWidth,
            height: bodyHeight
        )
        NSBezierPath(roundedRect: bodyRect, xRadius: bodyWidth / 2, yRadius: bodyWidth / 2).fill()

        let arcRadius = side * 0.19
        let arc = NSBezierPath()
        arc.appendArc(
            withCenter: NSPoint(x: rect.midX, y: rect.midY - side * 0.02),
            radius: arcRadius,
            startAngle: 200,
            endAngle: 340
        )
        arc.lineWidth = side * 0.055
        arc.lineCapStyle = .round
        arc.stroke()

        let stem = NSBezierPath()
        stem.move(to: NSPoint(x: rect.midX, y: rect.midY - side * 0.02 - arcRadius))
        stem.line(to: NSPoint(x: rect.midX, y: rect.midY - side * 0.02 - arcRadius - side * 0.06))
        stem.lineWidth = side * 0.055
        stem.lineCapStyle = .round
        stem.stroke()

        let base = NSBezierPath()
        let baseY = rect.midY - side * 0.02 - arcRadius - side * 0.06
        base.move(to: NSPoint(x: rect.midX - side * 0.11, y: baseY))
        base.line(to: NSPoint(x: rect.midX + side * 0.11, y: baseY))
        base.lineWidth = side * 0.055
        base.lineCapStyle = .round
        base.stroke()
    }

    private func drawBadge(_ badge: DSHMicStyle.Badge, in rect: NSRect) {
        guard badge != DSHMicStyle.Badge.none else { return }
        let diameter = rect.width * 0.36
        let badgeRect = NSRect(
            x: rect.maxX - diameter - rect.width * 0.05,
            y: rect.minY + rect.height * 0.05,
            width: diameter,
            height: diameter
        )
        NSColor(hex: 0xFFFFFF, alpha: 1).setFill()
        NSBezierPath(ovalIn: badgeRect).fill()
        switch badge {
        case .stop:
            NSColor(hex: 0xCF222E, alpha: 1).setFill()
            let inset = diameter * 0.30
            let square = badgeRect.insetBy(dx: inset, dy: inset)
            let path = NSBezierPath(
                roundedRect: square,
                xRadius: diameter * 0.10,
                yRadius: diameter * 0.10
            )
            path.fill()
        case .ellipsis:
            NSColor(hex: 0x6E7781, alpha: 1).setFill()
            let dot = diameter * 0.13
            for offset in [-1.0, 0.0, 1.0] {
                let centre = NSPoint(
                    x: badgeRect.midX + CGFloat(offset) * dot * 1.6,
                    y: badgeRect.midY
                )
                NSBezierPath(ovalIn: NSRect(
                    x: centre.x - dot / 2,
                    y: centre.y - dot / 2,
                    width: dot,
                    height: dot
                )).fill()
            }
        case .check:
            let path = NSBezierPath()
            path.move(to: NSPoint(x: badgeRect.minX + diameter * 0.26, y: badgeRect.midY))
            path.line(to: NSPoint(x: badgeRect.midX - diameter * 0.04, y: badgeRect.minY + diameter * 0.32))
            path.line(to: NSPoint(x: badgeRect.maxX - diameter * 0.24, y: badgeRect.maxY - diameter * 0.33))
            path.lineWidth = diameter * 0.13
            path.lineCapStyle = .round
            path.lineJoinStyle = .round
            NSColor(hex: 0x1A7F37, alpha: 1).setStroke()
            path.stroke()
        case .exclamation:
            NSColor(hex: 0xD97706, alpha: 1).setFill()
            // Upright "!": the dot sits at the bottom and the bar above it.
            // Drawing them the other way round renders an inverted "¡".
            let bar = NSRect(
                x: badgeRect.midX - diameter * 0.06,
                y: badgeRect.maxY - diameter * 0.20 - diameter * 0.34,
                width: diameter * 0.12,
                height: diameter * 0.34
            )
            NSBezierPath(roundedRect: bar, xRadius: diameter * 0.06, yRadius: diameter * 0.06).fill()
            let dot = diameter * 0.13
            NSBezierPath(ovalIn: NSRect(
                x: badgeRect.midX - dot / 2,
                y: badgeRect.minY + diameter * 0.22,
                width: dot,
                height: dot
            )).fill()
        case .slash:
            let path = NSBezierPath()
            path.move(to: NSPoint(x: badgeRect.minX + diameter * 0.28, y: badgeRect.minY + diameter * 0.28))
            path.line(to: NSPoint(x: badgeRect.maxX - diameter * 0.28, y: badgeRect.maxY - diameter * 0.28))
            path.lineWidth = diameter * 0.13
            path.lineCapStyle = .round
            NSColor(hex: 0x57606A, alpha: 1).setStroke()
            path.stroke()
        case .none:
            break
        }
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
        if dragMoved {
            onDragEnd?()
        } else {
            onClick?()
        }
        dragMoved = false
    }

    override func rightMouseDown(with event: NSEvent) {
        onMenu?(event)
    }
}

/// The floating microphone panel: borderless, always on top of the current space,
/// never key, clamped to the visible frame of the screen it lives on.
final class DSHFloatingMic {
    private enum Metrics {
        static let sizeMin: CGFloat = 20
        static let sizeMax: CGFloat = 64
        static let edgeMargin: CGFloat = 24
    }

    private let runtime: DSHRuntime
    private let panel: NSPanel
    private let view: DSHFloatingMicView
    private var size: CGFloat
    private var lastSentPosition: (x: Int, y: Int)?
    private var screenObserver: NSObjectProtocol?
    private(set) var isVisible = true

    init(runtime: DSHRuntime, size: Int) {
        self.runtime = runtime
        self.size = CGFloat(max(Metrics.sizeMin, min(Metrics.sizeMax, CGFloat(size))))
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
            // A disconnected helper would only queue a trigger that can never
            // be delivered, so the click is ignored instead.
            guard let runtime = runtime, runtime.state != "disconnected" else { return }
            _ = runtime.sendControl(["type": "toggle-dictation"])
        }
        view.onMenu = { [weak self, weak runtime] event in
            guard let self = self, let runtime = runtime else { return }
            let point = self.view.convert(event.locationInWindow, from: nil)
            let menu = NSMenu(title: "DSH 语音输入")
            // Same header as the menu bar and the IMK menu: 状态 / 引擎 / 错误 / 告警.
            runtime.buildUnifiedMenu(into: menu)
            menu.popUp(positioning: nil, at: point, in: self.view)
        }
        view.onDragEnd = { [weak self] in
            self?.clampToScreen()
            self?.persistPosition()
        }
        // Block-based observer: a plain (non-NSObject) class must not rely on
        // selector dispatch, and the token makes the release explicit.
        screenObserver = NotificationCenter.default.addObserver(
            forName: NSApplication.didChangeScreenParametersNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.clampToScreen()
        }
        applyStoredPosition(runtime.floatingMicPosition)
        panel.orderFrontRegardless()
    }

    deinit {
        if let screenObserver = screenObserver {
            NotificationCenter.default.removeObserver(screenObserver)
        }
    }

    private func screen(containing frame: NSRect) -> NSScreen? {
        let probe = NSPoint(x: frame.midX, y: frame.midY)
        return NSScreen.screens.first { $0.visibleFrame.contains(probe) }
            ?? NSScreen.main
            ?? NSScreen.screens.first
    }

    private func clampToScreen() {
        let frame = panel.frame
        guard let visible = screen(containing: frame)?.visibleFrame else { return }
        var origin = frame.origin
        origin.x = max(visible.minX, min(origin.x, visible.maxX - frame.width))
        origin.y = max(visible.minY, min(origin.y, visible.maxY - frame.height))
        if origin != frame.origin {
            panel.setFrameOrigin(origin)
        }
    }

    private func positionDefault() {
        let target = NSScreen.main ?? NSScreen.screens.first
        guard let visible = target?.visibleFrame else { return }
        panel.setFrameOrigin(NSPoint(
            x: visible.maxX - size - Metrics.edgeMargin,
            y: visible.minY + Metrics.edgeMargin
        ))
    }

    private func persistPosition() {
        let origin = panel.frame.origin
        let position = (x: Int(origin.x.rounded()), y: Int(origin.y.rounded()))
        if let sent = lastSentPosition, sent.x == position.x, sent.y == position.y {
            return
        }
        lastSentPosition = position
        _ = runtime.sendControl([
            "type": "set-mic-position",
            "x": position.x,
            "y": position.y,
        ])
    }

    /// Restore the stored position, or fall back to the canonical bottom-right
    /// corner with the 24 px edge margin when the helper has none.
    func applyStoredPosition(_ position: (x: Int, y: Int)?) {
        guard let position = position else {
            positionDefault()
            clampToScreen()
            // Forget the last position we reported, otherwise dragging back to
            // the old coordinates would look unchanged and never be persisted.
            lastSentPosition = nil
            return
        }
        panel.setFrameOrigin(NSPoint(x: CGFloat(position.x), y: CGFloat(position.y)))
        clampToScreen()
        lastSentPosition = position
    }

    func setState(_ state: String) {
        view.state = state
    }

    func setSize(_ value: Int) {
        let next = CGFloat(max(Metrics.sizeMin, min(Metrics.sizeMax, CGFloat(value))))
        guard next != size else { return }
        let centre = NSPoint(x: panel.frame.midX, y: panel.frame.midY)
        size = next
        let frame = NSRect(
            x: centre.x - next / 2,
            y: centre.y - next / 2,
            width: next,
            height: next
        )
        panel.setFrame(frame, display: true)
        view.frame = NSRect(x: 0, y: 0, width: next, height: next)
        view.needsLayout = true
        view.needsDisplay = true
        clampToScreen()
    }

    func setVisible(_ visible: Bool) {
        isVisible = visible
        if visible {
            clampToScreen()
            panel.orderFrontRegardless()
        } else {
            panel.orderOut(nil)
        }
    }

    func toggleVisibility() {
        setVisible(!isVisible)
    }

    func close() {
        if let screenObserver = screenObserver {
            NotificationCenter.default.removeObserver(screenObserver)
            self.screenObserver = nil
        }
        panel.orderOut(nil)
    }
}
