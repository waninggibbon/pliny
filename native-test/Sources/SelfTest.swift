import AppKit

/// Sends events to its own windows only. Nothing here reaches another app.
final class SelfTest {
    var test: DraftWindow!
    var passed = 0
    var failures: [String] = []
    var resyncs = 0
    let parts: Set<String>
    let drafts: [URL]
    var output: URL?

    init(_ arguments: [String]) {
        var rest = arguments
        if let flag = rest.firstIndex(of: "--out"), rest.indices.contains(flag + 1) {
            output = URL(fileURLWithPath: rest[flag + 1])
            rest.removeSubrange(flag...flag + 1)
        }
        let names: Set = ["checks", "mouse", "sweep", "scroll", "typing", "autocorrect"]
        let chosen = Set(rest).intersection(names)
        parts = chosen.isEmpty ? names : chosen
        drafts = rest.filter { !names.contains($0) }.map { URL(fileURLWithPath: $0) }
    }

    func run() -> Int32 {
        let activity = ProcessInfo.processInfo.beginActivity(options: [.userInteractive, .latencyCritical], reason: "self-test")
        defer { ProcessInfo.processInfo.endActivity(activity) }
        print("Load averages: \(loads()), macOS \(ProcessInfo.processInfo.operatingSystemVersionString)")
        for part in ["checks", "mouse", "sweep", "scroll", "typing", "autocorrect"] where parts.contains(part) {
            print("\n== \(part)")
            switch part {
            case "checks": runChecks()
            case "mouse": runMouse()
            case "sweep": runSweep()
            case "scroll": drafts.forEach(runScroll)
            case "typing": drafts.forEach(runTyping)
            default: runAutocorrect()
            }
        }
        close()
        print("\n\(passed) passed, \(failures.count) failed, \(resyncs) resyncs. Load averages: \(loads())")
        failures.forEach { print("FAILED  \($0)") }
        return failures.isEmpty && resyncs == 0 ? 0 : 1
    }

    func loads() -> String {
        var loads = [0.0, 0.0, 0.0]
        getloadavg(&loads, 3)
        return loads.map { String(format: "%.1f", $0) }.joined(separator: " ")
    }

    func expect(_ name: String, _ isTrue: Bool, _ detail: @autoclosure () -> String = "") {
        if isTrue {
            passed += 1
            print("ok      \(name)")
        } else {
            failures.append(name)
            print("FAILED  \(name): \(detail())")
        }
    }

    func expect<T: Equatable>(_ name: String, _ actual: T, _ wanted: T) {
        expect(name, actual == wanted, "got\n          \(String(reflecting: actual))\n        and not\n          \(String(reflecting: wanted))")
    }

    // `Swift.String` calls two ways of writing é equal, and the draft doesn't.
    func expect(_ name: String, _ actual: String, _ wanted: String) {
        expect(name, Array(actual.utf16) == Array(wanted.utf16), "got\n          \(actual.debugDescription)\n        and not\n          \(wanted.debugDescription)")
    }

    var view: DraftView { test.view }
    var file: String { (try? view.draft.fileText()) ?? "<error>" }

    func close() {
        guard let test else { return }
        resyncs += test.view.resyncs
        test.window.close()
        self.test = nil
    }

    func open(_ text: String, _ mode: ViewMode = .hidden, corrects: Bool = false, folder: URL? = nil) {
        close()
        do {
            test = try DraftWindow(name: "self-test", text: text, folder: folder, mode: mode)
        } catch {
            fatalError("can't open a draft: \(error)")
        }
        view.pasteboard = NSPasteboard.withUniqueName()
        view.isAutomaticSpellingCorrectionEnabled = corrects
        view.isAutomaticQuoteSubstitutionEnabled = corrects
        view.isAutomaticDashSubstitutionEnabled = corrects
        view.isAutomaticTextReplacementEnabled = corrects
        view.isContinuousSpellCheckingEnabled = corrects
        test.window.orderFrontRegardless()
        test.window.makeFirstResponder(view)
        spin(0.02)
    }

    func spin(_ seconds: Double) {
        let end = Date().addingTimeInterval(seconds)
        repeat {
            if let event = NSApp.nextEvent(matching: .any, until: end, inMode: .default, dequeue: true) {
                NSApp.sendEvent(event)
            }
        } while Date() < end
    }

    static let codes: [String: UInt16] = [
        "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9, "b": 11, "q": 12, "w": 13,
        "e": 14, "r": 15, "y": 16, "t": 17, "o": 31, "u": 32, "i": 34, "p": 35, "l": 37, "j": 38, "k": 40, "n": 45,
        "m": 46, " ": 49, ".": 47, "-": 27, "\"": 39, "*": 28, "#": 20, "1": 18,
    ]

    func event(_ type: NSEvent.EventType, _ characters: String, code: UInt16, _ modifiers: NSEvent.ModifierFlags) -> NSEvent {
        NSEvent.keyEvent(
            with: type, location: .zero, modifierFlags: modifiers, timestamp: ProcessInfo.processInfo.systemUptime,
            windowNumber: test.window.windowNumber, context: nil, characters: characters,
            charactersIgnoringModifiers: characters, isARepeat: false, keyCode: code)!
    }

    func press(_ characters: String, code: UInt16, _ modifiers: NSEvent.ModifierFlags = []) {
        test.window.sendEvent(event(.keyDown, characters, code: code, modifiers))
        test.window.sendEvent(event(.keyUp, characters, code: code, modifiers))
    }

    func type(_ text: String, pause: Double = 0) {
        for character in text {
            let key = String(character)
            press(key, code: Self.codes[key.lowercased()] ?? 0, "\"*#".contains(character) ? .shift : [])
            if pause > 0 { spin(pause) }
        }
    }

    enum Key {
        case enter, backspace, delete, tab, left, right, up, down
    }

    func press(_ key: Key, _ modifiers: NSEvent.ModifierFlags = []) {
        let arrow = modifiers.union([.function, .numericPad])
        switch key {
        case .enter: press("\r", code: 36, modifiers)
        case .backspace: press("\u{7f}", code: 51, modifiers)
        case .delete: press("\u{F728}", code: 117, modifiers.union(.function))
        case .tab: press(modifiers.contains(.shift) ? "\u{19}" : "\t", code: 48, modifiers)
        case .left: press("\u{F702}", code: 123, arrow)
        case .right: press("\u{F703}", code: 124, arrow)
        case .down: press("\u{F701}", code: 125, arrow)
        case .up: press("\u{F700}", code: 126, arrow)
        }
    }

    /// Runs the menu item with a shortcut. An app that isn't in front has no key window, so the
    /// item can't find the view by itself.
    func shortcut(_ key: String, _ modifiers: NSEvent.ModifierFlags = .command) {
        let items = NSApp.mainMenu?.items.flatMap { $0.submenu?.items ?? [] } ?? []
        let found = items.first { $0.keyEquivalent == key && $0.keyEquivalentModifierMask == modifiers }
        guard let found, let action = found.action, NSApp.sendAction(action, to: view, from: found) else {
            expect("there's a menu item for \(key)", false)
            return
        }
    }

    func click(_ point: NSPoint, to end: NSPoint? = nil, count: Int = 1, _ modifiers: NSEvent.ModifierFlags = []) {
        func event(_ type: NSEvent.EventType, _ point: NSPoint, _ clicks: Int) -> NSEvent {
            NSEvent.mouseEvent(
                with: type, location: point, modifierFlags: modifiers, timestamp: ProcessInfo.processInfo.systemUptime,
                windowNumber: test.window.windowNumber, context: nil, eventNumber: 0, clickCount: clicks, pressure: 1)!
        }
        var events: [() -> NSEvent] = []
        for clicks in 1...count {
            events.append { event(.leftMouseDown, point, clicks) }
            if let end {
                for step in 1...6 {
                    let part = CGFloat(step) / 6
                    let place = NSPoint(x: point.x + (end.x - point.x) * part, y: point.y + (end.y - point.y) * part)
                    events.append { event(.leftMouseDragged, place, clicks) }
                }
            }
            events.append { event(.leftMouseUp, end ?? point, clicks) }
        }
        // A text view can wait for the next event inside `mouseDown`, so the timer runs there too.
        for (index, event) in events.enumerated() {
            let timer = Timer(timeInterval: 0.03 * Double(index + 1), repeats: false) { _ in NSApp.postEvent(event(), atStart: false) }
            RunLoop.main.add(timer, forMode: .common)
            RunLoop.main.add(timer, forMode: .eventTracking)
        }
        spin(0.03 * Double(events.count) + NSEvent.doubleClickInterval + 0.1)
    }

    /// The left edge of a character, in the window.
    func point(_ offset: Int) -> NSPoint {
        let rect = view.firstRect(forCharacterRange: NSRange(location: offset, length: 1), actualRange: nil)
        let inWindow = test.window.convertFromScreen(rect)
        return NSPoint(x: inWindow.minX + 1, y: inWindow.midY)
    }

    func offset(_ text: String) -> Int {
        (view.screenText as NSString).range(of: text).location
    }

    func select(_ text: String) {
        view.setSelectedRange((view.screenText as NSString).range(of: text))
    }

    func putCursor(after text: String) {
        view.setSelectedRange(NSRange(location: NSMaxRange((view.screenText as NSString).range(of: text)), length: 0))
    }

    func putCursor(before text: String) {
        view.setSelectedRange(NSRange(location: offset(text), length: 0))
    }

    struct Line: Equatable {
        let offset: Int
        let x: CGFloat
        let y: CGFloat
    }

    /// Every line in the window, from the top of the visible part.
    func visibleLines() -> [Line] {
        let layout = view.draftLayout
        let visible = view.visibleRect
        let origin = view.textContainerOrigin
        guard let shown = layout.textViewportLayoutController.viewportRange else { return [] }
        var lines: [Line] = []
        layout.enumerateTextLayoutFragments(from: shown.location, options: []) { fragment in
            guard fragment.rangeInElement.location.compare(shown.endLocation) == .orderedAscending else { return false }
            let start = layout.offset(from: layout.documentRange.location, to: fragment.rangeInElement.location)
            for line in fragment.textLineFragments {
                let y = fragment.layoutFragmentFrame.minY + line.typographicBounds.minY + origin.y - visible.minY
                if y + line.typographicBounds.height > 0, y < visible.height {
                    let x = fragment.layoutFragmentFrame.minX + line.typographicBounds.minX
                    lines.append(Line(offset: start + line.characterRange.location, x: x, y: y))
                }
            }
            return true
        }
        return lines
    }

    /// The furthest that a line moved between two states, and how many lines were in both.
    func shift(_ before: [Line], _ after: [Line], from edited: Int = .max, by added: Int = 0) -> (count: Int, most: CGFloat) {
        let places = Dictionary(before.map { ($0.offset, $0) }, uniquingKeysWith: { first, _ in first })
        var most: CGFloat = 0
        var count = 0
        for line in after {
            guard let old = places[line.offset > edited ? line.offset - added : line.offset] else { continue }
            count += 1
            most = max(most, abs(old.y - line.y), abs(old.x - line.x))
        }
        return (count, most)
    }

    func show() {
        test.window.displayIfNeeded()
        CATransaction.flush()
    }

    func savePicture(_ name: String) {
        guard let output, let content = test.window.contentView else { return }
        show()
        guard let bitmap = content.bitmapImageRepForCachingDisplay(in: content.bounds) else { return }
        content.cacheDisplay(in: content.bounds, to: bitmap)
        do {
            try bitmap.representation(using: .png, properties: [:])?.write(to: output.appendingPathComponent("\(name).png"))
        } catch {
            print("Can't save \(name): \(error)")
        }
    }
}
