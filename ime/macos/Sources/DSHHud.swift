import AppKit
import ApplicationServices
import Foundation

/// Where the focused text caret is, which app owns it, and how it was found.
private struct DSHCaretTarget {
    let rect: CGRect?
    let appName: String?
    let source: String
}

/// Immutable copy of the screen geometry, captured on the main thread so the
/// Accessibility probe can run on a background queue without touching AppKit.
private struct DSHScreenSnapshot {
    let primaryHeight: CGFloat
    let frames: [CGRect]
    let visibleFrames: [CGRect]

    static func capture() -> DSHScreenSnapshot {
        let screens = NSScreen.screens
        return DSHScreenSnapshot(
            primaryHeight: screens.first?.frame.height ?? 0,
            frames: screens.map { $0.frame },
            visibleFrames: screens.map { $0.visibleFrame }
        )
    }

    func contains(_ point: CGPoint) -> Bool {
        frames.contains { $0.contains(point) }
    }

    func visibleFrame(containing point: CGPoint) -> CGRect? {
        for (index, frame) in frames.enumerated() where frame.contains(point) {
            return visibleFrames[index]
        }
        return visibleFrames.first
    }
}

/// Resolve the caret through Accessibility first, then the active IMK client's
/// own caret rectangle, then the focused element's frame. The pointer is only
/// the final fallback. Every AX call is bounded by a short messaging timeout and
/// the whole probe runs off the main thread so a hung client cannot stall the
/// event tap.
private enum DSHCaret {
    /// AX messaging timeout in seconds; a busy or unresponsive target app must
    /// not hold the HUD probe for longer than this.
    static let messagingTimeout: Float = 0.15
    private static var enhancedPID: pid_t?

    static func current(
        appPID: pid_t?,
        appName: String?,
        controllerRect: CGRect?,
        screens: DSHScreenSnapshot
    ) -> DSHCaretTarget {
        let candidates = AXIsProcessTrusted() ? focusedCandidates(appPID: appPID) : []

        for element in candidates {
            if let rect = caretRect(on: element, screens: screens) {
                return DSHCaretTarget(rect: rect, appName: appName, source: "ax")
            }
        }
        if let rect = normalizedControllerRect(controllerRect), isPlausibleCaret(rect, screens: screens) {
            return DSHCaretTarget(rect: rect, appName: appName, source: "imk")
        }
        if appName != nil {
            for element in candidates {
                if let frame = frameRect(on: element) {
                    let rect = convertAXRect(frame, screens: screens)
                    if isPlausibleFrame(rect, screens: screens) {
                        return DSHCaretTarget(rect: rect, appName: appName, source: "ax-element")
                    }
                }
            }
            if let pid = appPID {
                let appElement = bounded(AXUIElementCreateApplication(pid))
                if let window = element(appElement, kAXFocusedWindowAttribute as CFString),
                   let frame = frameRect(on: window) {
                    let rect = convertAXRect(frame, screens: screens)
                    if isPlausibleFrame(rect, screens: screens) {
                        return DSHCaretTarget(rect: rect, appName: appName, source: "ax-window")
                    }
                }
            }
        }
        return DSHCaretTarget(rect: nil, appName: appName, source: "pointer")
    }

    private static func bounded(_ element: AXUIElement) -> AXUIElement {
        // Bounds every AX IPC call for this element; without it a busy target
        // app can block the probe (and previously the main thread) for seconds.
        _ = AXUIElementSetMessagingTimeout(element, messagingTimeout)
        return element
    }

    private static func focusedCandidates(appPID: pid_t?) -> [AXUIElement] {
        var result: [AXUIElement] = []
        let system = bounded(AXUIElementCreateSystemWide())
        if let focused = element(system, kAXFocusedUIElementAttribute as CFString) {
            result.append(bounded(focused))
        }
        guard let pid = appPID else { return result }
        let appElement = bounded(AXUIElementCreateApplication(pid))
        if enhancedPID != pid {
            enhancedPID = pid
            // Chromium and Electron expose their text accessibility tree only
            // after an AX client switches it on.
            AXUIElementSetAttributeValue(
                appElement,
                "AXEnhancedUserInterface" as CFString,
                kCFBooleanTrue
            )
            AXUIElementSetAttributeValue(
                appElement,
                "AXManualAccessibility" as CFString,
                kCFBooleanTrue
            )
        }
        if let focused = element(appElement, kAXFocusedUIElementAttribute as CFString),
           !result.contains(where: { CFEqual($0, focused) }) {
            result.append(bounded(focused))
        }
        return result
    }

    private static func caretRect(on element: AXUIElement, screens: DSHScreenSnapshot) -> CGRect? {
        var ranges: [CFRange] = []
        if let range = selectedRange(on: element) { ranges.append(range) }
        for range in selectedRanges(on: element) { ranges.append(range) }
        for range in ranges {
            let caret = range.location + max(0, range.length)
            if let raw = boundsForCaret(on: element, caret: caret) {
                let converted = convertAXRect(raw, screens: screens)
                if isPlausibleCaret(converted, screens: screens) { return converted }
            }
        }
        return nil
    }

    private static func boundsForCaret(on element: AXUIElement, caret: Int) -> CGRect? {
        guard caret >= 0, caret < 1_000_000 else { return nil }
        let next = bounds(on: element, range: CFRange(location: caret, length: 1))
            .flatMap { $0.height > 0 && $0.width > 0 ? $0 : nil }
        let previous = caret > 0
            ? bounds(on: element, range: CFRange(location: caret - 1, length: 1))
                .flatMap { $0.height > 0 && $0.width > 0 ? $0 : nil }
            : nil
        let zero = bounds(on: element, range: CFRange(location: caret, length: 0))
            .flatMap { $0.height > 0 ? $0 : nil }
        if let next = next, let previous = previous {
            let sameLine = abs(next.midY - previous.midY)
                < max(1, min(next.height, previous.height) * 0.5)
            if sameLine {
                return CGRect(
                    x: next.minX,
                    y: next.minY,
                    width: max(1, next.width),
                    height: next.height
                )
            }
            return CGRect(x: previous.maxX, y: previous.minY, width: 1, height: previous.height)
        }
        if let next = next {
            return CGRect(
                x: next.minX,
                y: next.minY,
                width: max(1, next.width),
                height: next.height
            )
        }
        if let previous = previous {
            return CGRect(x: previous.maxX, y: previous.minY, width: 1, height: previous.height)
        }
        // A zero-length range is the last AX fallback: AppKit reports its y at
        // the text container's first line rather than the caret's line.
        if let zero = zero {
            return CGRect(
                x: zero.minX,
                y: zero.minY,
                width: max(1, zero.width),
                height: zero.height
            )
        }
        return nil
    }

    private static func bounds(on element: AXUIElement, range: CFRange) -> CGRect? {
        var mutable = range
        guard let value = AXValueCreate(.cfRange, &mutable) else { return nil }
        var output: CFTypeRef?
        guard AXUIElementCopyParameterizedAttributeValue(
            element,
            kAXBoundsForRangeParameterizedAttribute as CFString,
            value,
            &output
        ) == .success,
              let output = output,
              CFGetTypeID(output) == AXValueGetTypeID() else {
            return nil
        }
        var rect = CGRect.zero
        guard AXValueGetValue(output as! AXValue, .cgRect, &rect) else { return nil }
        guard rect.origin.x.isFinite, rect.origin.y.isFinite,
              rect.width.isFinite, rect.height.isFinite,
              abs(rect.origin.x) < 1_000_000, abs(rect.origin.y) < 1_000_000,
              rect.width >= 0, rect.height > 0, rect.height <= 400 else {
            return nil
        }
        return rect
    }

    private static func selectedRange(on element: AXUIElement) -> CFRange? {
        guard let value = attribute(element, kAXSelectedTextRangeAttribute as CFString),
              CFGetTypeID(value) == AXValueGetTypeID() else {
            return nil
        }
        var range = CFRange()
        guard AXValueGetValue(value as! AXValue, .cfRange, &range),
              range.location >= 0, range.location < 1_000_000,
              range.length >= 0, range.length < 1_000_000 else {
            return nil
        }
        return range
    }

    private static func selectedRanges(on element: AXUIElement) -> [CFRange] {
        guard let value = attribute(element, kAXSelectedTextRangesAttribute as CFString),
              CFGetTypeID(value) == CFArrayGetTypeID() else {
            return []
        }
        let array = value as! CFArray
        let count = CFArrayGetCount(array)
        var ranges: [CFRange] = []
        for index in 0..<min(count, 8) {
            guard let raw = CFArrayGetValueAtIndex(array, index) else { continue }
            let item = Unmanaged<CFTypeRef>.fromOpaque(raw).takeUnretainedValue()
            guard CFGetTypeID(item) == AXValueGetTypeID() else { continue }
            var range = CFRange()
            guard AXValueGetValue(item as! AXValue, .cfRange, &range),
                  range.location >= 0, range.location < 1_000_000,
                  range.length >= 0, range.length < 1_000_000 else {
                continue
            }
            ranges.append(range)
        }
        return ranges
    }

    private static func frameRect(on element: AXUIElement) -> CGRect? {
        guard let position = attribute(element, kAXPositionAttribute as CFString),
              CFGetTypeID(position) == AXValueGetTypeID(),
              let size = attribute(element, kAXSizeAttribute as CFString),
              CFGetTypeID(size) == AXValueGetTypeID() else {
            return nil
        }
        var point = CGPoint.zero
        var dimensions = CGSize.zero
        guard AXValueGetValue(position as! AXValue, .cgPoint, &point),
              AXValueGetValue(size as! AXValue, .cgSize, &dimensions),
              point.x.isFinite, point.y.isFinite,
              dimensions.width.isFinite, dimensions.height.isFinite,
              dimensions.width > 0, dimensions.height > 0,
              abs(point.x) < 1_000_000, abs(point.y) < 1_000_000 else {
            return nil
        }
        return CGRect(origin: point, size: dimensions)
    }

    private static func attribute(_ element: AXUIElement, _ name: CFString) -> CFTypeRef? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, name, &value) == .success else { return nil }
        return value
    }

    private static func element(_ element: AXUIElement, _ name: CFString) -> AXUIElement? {
        guard let value = attribute(element, name),
              CFGetTypeID(value) == AXUIElementGetTypeID() else {
            return nil
        }
        return (value as! AXUIElement)
    }

    /// AX rectangles use the primary display's top-left origin; AppKit HUD
    /// placement uses the bottom-left origin shared by all screens.
    private static func convertAXRect(_ rect: CGRect, screens: DSHScreenSnapshot) -> CGRect {
        let convertedY = screens.primaryHeight - rect.origin.y - rect.height
        return CGRect(
            x: rect.origin.x,
            y: convertedY,
            width: max(1, rect.width),
            height: max(1, rect.height)
        )
    }

    private static func normalizedControllerRect(_ rect: CGRect?) -> CGRect? {
        guard let rect = rect,
              rect.origin.x.isFinite, rect.origin.y.isFinite,
              rect.width.isFinite, rect.height.isFinite else {
            return nil
        }
        let height = abs(rect.height)
        let width = abs(rect.width)
        guard height >= 4, height <= 300, width <= 600 else { return nil }
        let minX = min(rect.origin.x, rect.origin.x + rect.width)
        let minY = min(rect.origin.y, rect.origin.y + rect.height)
        return CGRect(x: minX, y: minY, width: max(1, width), height: height)
    }

    /// Reject zero-height/zero-origin/off-screen bounds that browsers and IMK
    /// clients return for rich-text (contenteditable) fields. A bad candidate
    /// must fall through to the next source instead of being clamped into the
    /// bottom-left screen corner.
    private static func isPlausibleCaret(_ rect: CGRect, screens: DSHScreenSnapshot) -> Bool {
        guard rect.origin.x.isFinite, rect.origin.y.isFinite,
              rect.width.isFinite, rect.height.isFinite,
              rect.height >= 4, rect.height <= 300,
              rect.width >= 0, rect.width <= 600 else {
            return false
        }
        if rect.minX <= 1, rect.minY <= 1 { return false }
        return screens.contains(CGPoint(x: rect.minX, y: rect.midY))
    }

    private static func isPlausibleFrame(_ rect: CGRect, screens: DSHScreenSnapshot) -> Bool {
        guard rect.origin.x.isFinite, rect.origin.y.isFinite,
              rect.width.isFinite, rect.height.isFinite,
              rect.width >= 2, rect.height >= 2 else {
            return false
        }
        return screens.frames.contains { $0.intersects(rect) }
    }
}

/// Canonical HUD tokens mirrored from `ime/shared/ui-spec.json`.
private enum DSHHudStyle {
    static let background: UInt32 = 0x1C1C20
    static let backgroundAlpha: CGFloat = 0.92
    static let borderAlpha: CGFloat = 0.14
    static let borderWidth: CGFloat = 1
    static let paddingX: CGFloat = 14
    static let paddingY: CGFloat = 12
    static let minWidth: CGFloat = 220
    static let maxWidth: CGFloat = 420
    static let titleSize: CGFloat = 14
    static let subtitleSize: CGFloat = 12
    static let subtitleColor: UInt32 = 0xBEBEC6
    static let errorDisplayMs = 5_000
    static let offsetFromCaret: CGFloat = 8

    static func accentColor(for state: String) -> NSColor {
        switch state {
        case "recording":
            return NSColor(dshHex: 0xFF9E94, alpha: 1)
        case "transcribing":
            return NSColor(dshHex: 0xFFD88A, alpha: 1)
        case "preparing", "loading":
            return NSColor(dshHex: 0xB6CCFF, alpha: 1)
        case "preview":
            return NSColor(dshHex: 0xF5F5F5, alpha: 1)
        case "error":
            return NSColor(dshHex: 0xFF8A80, alpha: 1)
        default:
            return NSColor(dshHex: 0xF5F5F5, alpha: 1)
        }
    }
}

private extension NSColor {
    convenience init(dshHex: UInt32, alpha: CGFloat) {
        self.init(
            srgbRed: CGFloat((dshHex >> 16) & 0xFF) / 255,
            green: CGFloat((dshHex >> 8) & 0xFF) / 255,
            blue: CGFloat(dshHex & 0xFF) / 255,
            alpha: alpha
        )
    }
}

private final class DSHHudView: NSView {
    var mainText = ""
    var detailText = ""
    var mainHeight: CGFloat = 0
    var detailHeight: CGFloat = 0
    var accent = NSColor.white

    override func draw(_ dirtyRect: NSRect) {
        let path = NSBezierPath(
            roundedRect: bounds,
            xRadius: 10, // statusHud.cornerRadius = 10 in ime/shared/ui-spec.json
            yRadius: 10
        )
        NSColor(dshHex: DSHHudStyle.background, alpha: DSHHudStyle.backgroundAlpha).setFill()
        path.fill()
        NSColor(white: 1, alpha: DSHHudStyle.borderAlpha).setStroke()
        path.lineWidth = DSHHudStyle.borderWidth
        path.stroke()

        let style = NSMutableParagraphStyle()
        style.lineBreakMode = .byWordWrapping
        let width = bounds.width - DSHHudStyle.paddingX * 2
        if !mainText.isEmpty {
            let attrs: [NSAttributedString.Key: Any] = [
                .font: NSFont.systemFont(ofSize: DSHHudStyle.titleSize, weight: .semibold),
                .foregroundColor: accent,
                .paragraphStyle: style,
            ]
            let rect = NSRect(
                x: DSHHudStyle.paddingX,
                y: bounds.height - DSHHudStyle.paddingY - mainHeight,
                width: width,
                height: mainHeight
            )
            (mainText as NSString).draw(in: rect, withAttributes: attrs)
        }
        if !detailText.isEmpty {
            let attrs: [NSAttributedString.Key: Any] = [
                .font: NSFont.systemFont(ofSize: DSHHudStyle.subtitleSize, weight: .regular),
                .foregroundColor: NSColor(dshHex: DSHHudStyle.subtitleColor, alpha: 1),
                .paragraphStyle: style,
            ]
            let rect = NSRect(
                x: DSHHudStyle.paddingX,
                y: DSHHudStyle.paddingY,
                width: width,
                height: detailHeight
            )
            (detailText as NSString).draw(in: rect, withAttributes: attrs)
        }
    }
}

/// A click-through panel that follows the text caret and shows state and preview.
final class DSHHud {
    private let panel: NSPanel
    private let view: DSHHudView
    private let probeQueue = DispatchQueue(
        label: "io.github.inputmethod.dshspeechime.hud-caret",
        qos: .userInitiated
    )
    private var timer: Timer?
    private var probing = false
    /// Incremented by every hide/stop; a probe that finishes afterwards must not
    /// resurrect a panel the runtime has already dismissed.
    private var generation = 0
    private var stateValue = "idle"
    private var message = ""
    private var hint = ""
    private var errorMessage: String?
    private var errorUntil: Date?
    private var enabled = true
    private var lastCaretDebug = ""

    init() {
        let frame = NSRect(x: 0, y: 0, width: DSHHudStyle.minWidth, height: 54)
        panel = NSPanel(
            contentRect: frame,
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        view = DSHHudView(frame: frame)
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.level = .statusBar
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary, .ignoresCycle]
        panel.hidesOnDeactivate = false
        panel.ignoresMouseEvents = true
        panel.becomesKeyOnlyIfNeeded = true
        panel.contentView = view
    }

    /// Whether the settings page wants the caret HUD at all. Errors still show;
    /// ordinary state changes are simply not rendered.
    func setEnabled(_ enabled: Bool) {
        self.enabled = enabled
        refresh()
    }

    func update(state: String, message: String, hint: String, preserveError: Bool) {
        stateValue = state
        self.message = message
        self.hint = hint
        if state == "idle" || state == "disconnected" {
            // `preserveError: true` keeps a fresh error visible for its 5 s
            // window instead of clearing it as the state falls back to idle.
            if !preserveError {
                errorMessage = nil
                errorUntil = nil
            }
        }
        refresh()
    }

    func showError(_ text: String, duration: TimeInterval? = nil) {
        let seconds = duration ?? TimeInterval(DSHHudStyle.errorDisplayMs) / 1_000
        errorMessage = text
        errorUntil = Date().addingTimeInterval(seconds)
        refresh()
    }

    func stop() {
        stopTimer()
        generation &+= 1
        panel.orderOut(nil)
    }

    private func refresh() {
        if !Thread.isMainThread {
            DispatchQueue.main.async { [weak self] in self?.refresh() }
            return
        }
        if let until = errorUntil, Date() >= until {
            errorMessage = nil
            errorUntil = nil
        }
        let showingError = errorMessage != nil
        let mainText = showingError ? (errorMessage ?? "") : message
        let detailText = showingError ? "语音输入失败" : hint
        let accent = showingError
            ? DSHHudStyle.accentColor(for: "error")
            : DSHHudStyle.accentColor(for: stateValue)
        guard enabled || showingError else {
            hide()
            return
        }
        if mainText.isEmpty && detailText.isEmpty {
            hide()
            return
        }
        view.mainText = mainText
        view.detailText = detailText
        view.accent = accent
        startTimer()
        scheduleProbe()
    }

    private func startTimer() {
        guard timer == nil else { return }
        let timer = Timer(timeInterval: 0.3, repeats: true) { [weak self] _ in
            // Re-evaluate the error deadline here too: a `state: idle,
            // preserveError: true` event leaves no further helper traffic,
            // so only this timer can expire the transient error.
            self?.refresh()
        }
        RunLoop.main.add(timer, forMode: .common)
        self.timer = timer
    }

    private func stopTimer() {
        timer?.invalidate()
        timer = nil
    }

    private func hide() {
        stopTimer()
        generation &+= 1
        panel.orderOut(nil)
    }

    private func scheduleProbe() {
        guard !probing else { return }
        probing = true
        let generation = self.generation
        // Everything AppKit-owned is read here, on the main thread; the queue
        // only performs Accessibility IPC and pure geometry.
        let app = NSWorkspace.shared.frontmostApplication
        let appPID = app?.processIdentifier
        let appName = app?.localizedName
        let controllerRect = DSHRuntime.shared.activeControllerCaretRect()
        let screens = DSHScreenSnapshot.capture()
        probeQueue.async { [weak self] in
            let target = DSHCaret.current(
                appPID: appPID,
                appName: appName,
                controllerRect: controllerRect,
                screens: screens
            )
            DispatchQueue.main.async {
                guard let self = self else { return }
                self.probing = false
                guard generation == self.generation else { return }
                self.apply(target: target, screens: screens)
            }
        }
    }

    private func apply(target: DSHCaretTarget, screens: DSHScreenSnapshot) {
        if ProcessInfo.processInfo.environment["DSH_SPEECH_IME_DEBUG_CARET"] == "1" {
            let rectText = target.rect.map { NSStringFromRect($0) } ?? "none"
            let debug = "\(target.source) \(rectText) app=\(target.appName ?? "")"
            if debug != lastCaretDebug {
                lastCaretDebug = debug
                NSLog(
                    "DSH Speech IME: HUD anchor=%@ rect=%@ app=%@",
                    target.source,
                    rectText,
                    target.appName ?? ""
                )
            }
        }
        var detail = view.detailText
        if let appName = target.appName, !appName.isEmpty {
            detail = detail.isEmpty ? "输入到：\(appName)" : "\(detail)  ·  输入到：\(appName)"
        }

        let style = NSMutableParagraphStyle()
        style.lineBreakMode = .byWordWrapping
        let mainAttrs: [NSAttributedString.Key: Any] = [
            .font: NSFont.systemFont(ofSize: DSHHudStyle.titleSize, weight: .semibold),
            .paragraphStyle: style,
        ]
        let detailAttrs: [NSAttributedString.Key: Any] = [
            .font: NSFont.systemFont(ofSize: DSHHudStyle.subtitleSize, weight: .regular),
            .paragraphStyle: style,
        ]
        let options: NSString.DrawingOptions = [.usesLineFragmentOrigin, .usesFontLeading]
        let maxTextWidth = DSHHudStyle.maxWidth - DSHHudStyle.paddingX * 2
        let mainRect = (view.mainText as NSString).boundingRect(
            with: NSSize(width: maxTextWidth, height: 1000),
            options: options,
            attributes: mainAttrs
        )
        let detailRect = detail.isEmpty ? NSRect.zero : (detail as NSString).boundingRect(
            with: NSSize(width: maxTextWidth, height: 1000),
            options: options,
            attributes: detailAttrs
        )
        let mainHeight = ceil(mainRect.height)
        let detailHeight = ceil(detailRect.height)
        let contentWidth = max(ceil(mainRect.width), ceil(detailRect.width))
        let width = max(
            DSHHudStyle.minWidth,
            min(DSHHudStyle.maxWidth, contentWidth + DSHHudStyle.paddingX * 2)
        )
        let height = DSHHudStyle.paddingY * 2 + mainHeight + (detailHeight > 0 ? 4 + detailHeight : 0)
        let frame = NSRect(x: panel.frame.origin.x, y: panel.frame.origin.y, width: width, height: height)
        panel.setFrame(frame, display: true)
        view.frame = NSRect(x: 0, y: 0, width: width, height: height)
        view.detailText = detail
        view.mainHeight = mainHeight
        view.detailHeight = detailHeight
        view.needsDisplay = true

        let mouse = NSEvent.mouseLocation
        let anchor = target.rect.map { CGPoint(x: $0.midX, y: $0.midY) } ?? mouse
        let visible = screens.visibleFrame(containing: anchor)
            ?? CGRect(x: 0, y: 0, width: 1440, height: 900)
        var x: CGFloat
        var y: CGFloat
        if let caret = target.rect {
            x = caret.minX
            y = caret.minY - height - DSHHudStyle.offsetFromCaret
            if y < visible.minY + 4 { y = caret.maxY + DSHHudStyle.offsetFromCaret }
        } else {
            x = mouse.x + 14
            y = mouse.y - height - 14
        }
        x = max(visible.minX + 4, min(x, visible.maxX - width - 4))
        y = max(visible.minY + 4, min(y, visible.maxY - height - 4))
        panel.setFrameOrigin(NSPoint(x: x, y: y))
        if !panel.isVisible { panel.orderFrontRegardless() }
    }
}
