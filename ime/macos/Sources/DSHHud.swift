import AppKit
import ApplicationServices
import Foundation

/// Where the focused text caret is, which app owns it, and how it was found.
private struct DSHCaretTarget {
    let rect: CGRect?
    let appName: String?
    let source: String
}

/// Resolve the caret through Accessibility first, then the active IMK client's
/// own caret rectangle, then the focused element's frame. The pointer is only
/// the final fallback.
private enum DSHCaret {
    private static var enhancedPID: pid_t?

    static func current(controllerRect: () -> CGRect?) -> DSHCaretTarget {
        let app = NSWorkspace.shared.frontmostApplication
        let appName = app?.localizedName
        let candidates = AXIsProcessTrusted() ? focusedCandidates(app: app) : []

        for element in candidates {
            if let rect = caretRect(on: element) {
                return DSHCaretTarget(rect: rect, appName: appName, source: "ax")
            }
        }
        if let rect = normalizedControllerRect(controllerRect()), isPlausibleCaret(rect) {
            return DSHCaretTarget(rect: rect, appName: appName, source: "imk")
        }
        if appName != nil {
            for element in candidates {
                if let frame = frameRect(on: element) {
                    let rect = convertAXRect(frame)
                    if isPlausibleFrame(rect) {
                        return DSHCaretTarget(rect: rect, appName: appName, source: "ax-element")
                    }
                }
            }
            if let pid = app?.processIdentifier {
                let appElement = AXUIElementCreateApplication(pid)
                if let window = element(appElement, kAXFocusedWindowAttribute as CFString),
                   let frame = frameRect(on: window) {
                    let rect = convertAXRect(frame)
                    if isPlausibleFrame(rect) {
                        return DSHCaretTarget(rect: rect, appName: appName, source: "ax-window")
                    }
                }
            }
        }
        return DSHCaretTarget(rect: nil, appName: appName, source: "pointer")
    }

    private static func focusedCandidates(app: NSRunningApplication?) -> [AXUIElement] {
        var result: [AXUIElement] = []
        let system = AXUIElementCreateSystemWide()
        if let focused = element(system, kAXFocusedUIElementAttribute as CFString) {
            result.append(focused)
        }
        guard let pid = app?.processIdentifier else { return result }
        let appElement = AXUIElementCreateApplication(pid)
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
            result.append(focused)
        }
        return result
    }

    private static func caretRect(on element: AXUIElement) -> CGRect? {
        var ranges: [CFRange] = []
        if let range = selectedRange(on: element) { ranges.append(range) }
        for range in selectedRanges(on: element) { ranges.append(range) }
        for range in ranges {
            let caret = range.location + max(0, range.length)
            if let raw = boundsForCaret(on: element, caret: caret) {
                let converted = convertAXRect(raw)
                if isPlausibleCaret(converted) { return converted }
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
    private static func convertAXRect(_ rect: CGRect) -> CGRect {
        let primaryHeight = NSScreen.screens.first?.frame.height
            ?? NSScreen.main?.frame.height
            ?? 0
        let convertedY = primaryHeight - rect.origin.y - rect.height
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
    private static func isPlausibleCaret(_ rect: CGRect) -> Bool {
        guard rect.origin.x.isFinite, rect.origin.y.isFinite,
              rect.width.isFinite, rect.height.isFinite,
              rect.height >= 4, rect.height <= 300,
              rect.width >= 0, rect.width <= 600 else {
            return false
        }
        if rect.minX <= 1, rect.minY <= 1 { return false }
        let probe = CGPoint(x: rect.minX, y: rect.midY)
        return NSScreen.screens.contains { $0.frame.contains(probe) }
    }

    private static func isPlausibleFrame(_ rect: CGRect) -> Bool {
        guard rect.origin.x.isFinite, rect.origin.y.isFinite,
              rect.width.isFinite, rect.height.isFinite,
              rect.width >= 2, rect.height >= 2 else {
            return false
        }
        return NSScreen.screens.contains { $0.frame.intersects(rect) }
    }
}

private final class DSHHudView: NSView {
    var mainText = ""
    var detailText = ""
    var mainHeight: CGFloat = 0
    var detailHeight: CGFloat = 0
    let padding: CGFloat = 12

    override func draw(_ dirtyRect: NSRect) {
        NSColor(calibratedWhite: 0.08, alpha: 0.92).setFill()
        NSBezierPath(roundedRect: bounds, xRadius: 8, yRadius: 8).fill()
        let style = NSMutableParagraphStyle()
        style.lineBreakMode = .byWordWrapping
        if !mainText.isEmpty {
            let attrs: [NSAttributedString.Key: Any] = [
                .font: NSFont.systemFont(ofSize: 13, weight: .semibold),
                .foregroundColor: NSColor.white,
                .paragraphStyle: style,
            ]
            let rect = NSRect(
                x: padding,
                y: bounds.height - padding - mainHeight,
                width: bounds.width - padding * 2,
                height: mainHeight
            )
            (mainText as NSString).draw(in: rect, withAttributes: attrs)
        }
        if !detailText.isEmpty {
            let attrs: [NSAttributedString.Key: Any] = [
                .font: NSFont.systemFont(ofSize: 11, weight: .regular),
                .foregroundColor: NSColor(calibratedWhite: 0.82, alpha: 1),
                .paragraphStyle: style,
            ]
            let rect = NSRect(
                x: padding,
                y: padding,
                width: bounds.width - padding * 2,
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
    private var timer: Timer?
    private var message = ""
    private var hint = ""
    private var errorMessage: String?
    private var errorUntil: Date?
    private let maxTextWidth: CGFloat = 360
    private var lastCaretDebug = ""

    init() {
        let frame = NSRect(x: 0, y: 0, width: 200, height: 54)
        panel = NSPanel(
            contentRect: frame,
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        view = DSHHudView(frame: NSRect(x: 0, y: 0, width: 200, height: 54))
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.level = .statusBar
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary, .ignoresCycle]
        panel.hidesOnDeactivate = false
        panel.ignoresMouseEvents = true
        panel.becomesKeyOnlyIfNeeded = true
        panel.contentView = view
        let timer = Timer(timeInterval: 0.3, repeats: true) { [weak self] _ in
            self?.refresh()
        }
        RunLoop.main.add(timer, forMode: .common)
        self.timer = timer
    }

    func update(message: String, hint: String) {
        self.message = message
        self.hint = hint
        refresh()
    }

    func showError(_ text: String) {
        errorMessage = text
        errorUntil = Date().addingTimeInterval(5)
        refresh()
    }

    func clear() {
        message = ""
        hint = ""
        errorMessage = nil
        errorUntil = nil
        panel.orderOut(nil)
    }

    func stop() {
        timer?.invalidate()
        timer = nil
        panel.orderOut(nil)
    }

    private func refresh() {
        if let until = errorUntil, Date() >= until {
            errorMessage = nil
            errorUntil = nil
        }
        let mainText = errorMessage ?? message
        let baseHint = errorMessage == nil ? hint : "语音输入失败"
        if mainText.isEmpty && baseHint.isEmpty {
            panel.orderOut(nil)
            return
        }
        let target = DSHCaret.current {
            DSHRuntime.shared.activeControllerCaretRect()
        }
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
        var detail = baseHint
        if let appName = target.appName, !appName.isEmpty {
            detail = detail.isEmpty ? "输入到：\(appName)" : "\(detail)  ·  输入到：\(appName)"
        }

        let style = NSMutableParagraphStyle()
        style.lineBreakMode = .byWordWrapping
        let mainAttrs: [NSAttributedString.Key: Any] = [
            .font: NSFont.systemFont(ofSize: 13, weight: .semibold),
            .paragraphStyle: style,
        ]
        let detailAttrs: [NSAttributedString.Key: Any] = [
            .font: NSFont.systemFont(ofSize: 11, weight: .regular),
            .paragraphStyle: style,
        ]
        let options: NSString.DrawingOptions = [.usesLineFragmentOrigin, .usesFontLeading]
        let mainRect = (mainText as NSString).boundingRect(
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
        let width = max(120, min(maxTextWidth, contentWidth) + view.padding * 2)
        let height = view.padding * 2 + mainHeight + (detailHeight > 0 ? 4 + detailHeight : 0)
        let frame = NSRect(x: panel.frame.origin.x, y: panel.frame.origin.y, width: width, height: height)
        panel.setFrame(frame, display: true)
        view.frame = NSRect(x: 0, y: 0, width: width, height: height)
        view.mainText = mainText
        view.detailText = detail
        view.mainHeight = mainHeight
        view.detailHeight = detailHeight
        view.needsDisplay = true

        let mouse = NSEvent.mouseLocation
        let anchor = target.rect.map { CGPoint(x: $0.midX, y: $0.midY) } ?? mouse
        let screen = NSScreen.screens.first { $0.frame.contains(anchor) }
            ?? NSScreen.main
            ?? NSScreen.screens.first
        let visible = screen?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        var x: CGFloat
        var y: CGFloat
        if let caret = target.rect {
            x = caret.minX
            y = caret.minY - height - 6
            if y < visible.minY + 4 { y = caret.maxY + 6 }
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
