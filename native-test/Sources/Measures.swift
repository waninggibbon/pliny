import AppKit

private struct Random {
    var state: UInt64

    mutating func below(_ limit: Int) -> Int {
        state = state &* 6_364_136_223_846_793_005 &+ 1_442_695_040_888_963_407
        return Int((state >> 33) % UInt64(max(limit, 1)))
    }
}

private func milliseconds(_ seconds: Double) -> String {
    String(format: "%.2f", seconds * 1000)
}

private func percentile(_ times: [Double], _ part: Double) -> Double {
    let sorted = times.sorted()
    guard !sorted.isEmpty else { return 0 }
    return sorted[min(sorted.count - 1, max(0, Int((Double(sorted.count) * part).rounded(.up)) - 1))]
}

private func threadTime() -> Double {
    Double(clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID)) / 1e9
}

extension SelfTest {
    /// Presses random keys in the window, and gives the same commands to a `DraftText` with no
    /// window. The window mustn't make a difference.
    func runSweep() {
        var starts = drafts.filter { !$0.lastPathComponent.contains("0k") }.compactMap { try? String(contentsOf: $0, encoding: .utf8) }
        starts += [
            "", "one\n", "- one\n- two\n  - three\n", "1. a\n2. b\n\ntext\n", "> q\n> - i\n", "a **b** `c` [d](e) f\n",
            "| A | B |\n|---|---|\n| c | d |\n\nx\n", "# h\ntext\n\n```\ncode\n\nmore\n```\n", "a\r\n\r\n- b\r\n", "- [ ] t\n\n***\n\nz",
            "x\n\n[^1]: note\n", "雨 é 👍🏽 **e\u{301}**\n",
        ]
        let letters = ["a", "b", " ", " ", "*", "*", "`", "-", "#", "1", ".", ">", "[", "]", "(", ")", "|", "é", "👍🏽", "雨", "_", "~", "\\"]
        var steps = 0, refusals = 0, kinds: [String: Int] = [:]
        for (number, start) in starts.enumerated() {
            for seed in 0..<12 {
                var random = Random(state: UInt64(number * 100 + seed))
                let mode: ViewMode = seed % 2 == 0 ? .hidden : .faded
                open(start, mode)
                guard let other = try? DraftText(fileText: start, mode: mode) else { continue }
                var done: [String] = []
                for _ in 0..<60 {
                    var name = "", command: Command?
                    func choose(_ title: String, _ wanted: Command, _ act: () -> Void) {
                        (name, command) = (title, wanted)
                        act()
                    }
                    let length = (view.screenText as NSString).length
                    switch random.below(30) {
                    case 0...9:
                        let letter = letters[random.below(letters.count)]
                        choose("type \(letter)", .type(text: letter)) { type(letter) }
                    case 10, 11: choose("enter", .newLine) { press(.enter) }
                    case 12: choose("shift-enter", .lineBreak) { press(.enter, .shift) }
                    case 13, 14: choose("backspace", .backspace) { press(.backspace) }
                    case 15: choose("delete", .delete) { press(.delete) }
                    case 16: choose("alt-backspace", .deleteWordBefore) { press(.backspace, .option) }
                    case 17: choose("alt-delete", .deleteWordAfter) { press(.delete, .option) }
                    case 18: choose("tab", .indent) { press(.tab) }
                    case 19: choose("shift-tab", .outdent) { press(.tab, .shift) }
                    case 20: choose("bold", .format(format: .bold)) { shortcut("b") }
                    case 21: choose("list", .bulletedList) { shortcut("8", [.command, .shift]) }
                    case 22: choose("undo", .undo) { shortcut("z") }
                    case 23: choose("redo", .redo) { shortcut("z", [.command, .shift]) }
                    case 24:
                        let text = "漢"
                        choose("compose", .type(text: text)) {
                            let nowhere = NSRange(location: NSNotFound, length: 0)
                            view.setMarkedText("か", selectedRange: NSRange(location: 1, length: 0), replacementRange: nowhere)
                            view.setMarkedText("かん", selectedRange: NSRange(location: 2, length: 0), replacementRange: nowhere)
                            view.insertText(text, replacementRange: nowhere)
                        }
                    case 25:
                        name = "arrow"
                        press([Key.left, .right, .up, .down][random.below(4)], [[], .shift, .option][random.below(3)])
                    case 26:
                        name = "switch mode"
                        shortcut("/")
                        if let page = try? other.setMode(mode: view.mode) {
                            _ = try? other.select(selection: page.selection)
                        }
                    default:
                        let first = random.below(length + 1)
                        let isCursor = random.below(3) > 0
                        let range = NSRange(location: first, length: isCursor ? 0 : random.below(min(12, length - first) + 1))
                        name = "select \(range)"
                        view.setSelectedRange((view.screenText as NSString).rangeOfComposedCharacterSequences(for: range))
                    }
                    if let command {
                        _ = try? other.run(command: command)
                    }
                    if name == "arrow" || name.hasPrefix("select") {
                        _ = try? other.select(selection: view.selected)
                    }
                    done.append(name)
                    steps += 1
                    let isSame = Array(file.utf8) == Array(((try? other.fileText()) ?? "").utf8)
                    if !isSame || view.resyncs > 0 {
                        kinds[name.components(separatedBy: " ")[0], default: 0] += 1
                        let title = "sweep \(number)/\(seed) after \(done.count) steps, \(name)"
                        expect(title, isSame && view.resyncs == 0, "\(done.suffix(6)), resyncs \(view.resyncs)\n   window: \(file.debugDescription)\n   alone:  \(((try? other.fileText()) ?? "").debugDescription)")
                        break
                    }
                }
                refusals += view.refusals
            }
        }
        print("        \(steps) random keys and commands in \(starts.count) drafts. The view's own edit was refused \(refusals) times")
        expect("the window never differs from the draft alone", kinds.isEmpty, "\(kinds)")
    }

    func runScroll(_ file: URL) {
        guard let text = try? String(contentsOf: file, encoding: .utf8) else { return }
        let words = text.split(whereSeparator: \.isWhitespace).count
        guard words > 5000 else { return }
        for keepsLayout in [true, false] {
            let start = now()
            open(text, folder: file.deletingLastPathComponent())
            show()
            let opening = now() - start
            view.keepsLayout = keepsLayout
            if !keepsLayout {
                shortcut("/")
                shortcut("/")
            }
            spin(0.3)
            let clip = test.scrollView.contentView
            let name = "\(words) words, \(keepsLayout ? "all laid out" : "laid out as needed")"
            func scroll(to y: CGFloat) -> Double {
                let start = now()
                clip.scroll(to: clip.constrainBoundsRect(NSRect(origin: NSPoint(x: 0, y: y), size: clip.bounds.size)).origin)
                test.scrollView.reflectScrolledClipView(clip)
                show()
                return now() - start
            }
            _ = scroll(to: 0)
            var times: [Double] = [], jumps = 0, most: CGFloat = 0, back = 0
            var heights = [view.frame.height]
            var last = test.scrollView.verticalScroller?.doubleValue ?? 0
            while clip.bounds.maxY < view.frame.height - 1, times.count < 6000 {
                let before = visibleLines(), y = clip.bounds.minY
                times.append(scroll(to: y + 120))
                let moved = clip.bounds.minY - y
                let shifted = shift(before.map { Line(offset: $0.offset, x: $0.x, y: $0.y - moved) }, visibleLines()).most
                if shifted > 0.6 { jumps += 1 }
                most = max(most, shifted)
                let value = test.scrollView.verticalScroller?.doubleValue ?? 0
                if value < last - 1e-6 { back += 1 }
                last = value
                heights.append(view.frame.height)
                spin(0.001)
            }
            let range = "\(Int(heights.min() ?? 0)) to \(Int(heights.max() ?? 0))"
            print("        \(name): opened in \(milliseconds(opening)) ms. \(times.count) steps of 120 points: median \(milliseconds(percentile(times, 0.5))), 95% \(milliseconds(percentile(times, 0.95))), worst \(milliseconds(percentile(times, 1))) ms. The page's height went from \(range)")
            let isSteady = jumps == 0 && back == 0 && (heights.max() ?? 0) - (heights.min() ?? 0) < 1
            let detail = "\(jumps) jumps of up to \(most) points, the scroll bar went back \(back) times, height \(range)"
            if keepsLayout {
                expect("\(name): text and scroll bar are steady from top to bottom", isSteady, detail)
            } else {
                print("        \(name): \(detail)")
            }

            _ = scroll(to: 0)
            view.setSelectedRange(NSRange(location: 0, length: 0))
            let jump = now()
            press(.down, .command)
            show()
            let took = now() - jump
            let end = (view.screenText as NSString).length
            let isAtEnd = view.selectedRange().location == end && clip.bounds.maxY >= view.frame.height - Tokens.pageMargin - 40
            print("        \(name): Cmd+Down took \(milliseconds(took)) ms")
            expect("\(name): Cmd+Down shows the end", isAtEnd, "\(clip.bounds) of \(view.frame.height)")

            var drags: [Double] = [], off = 0.0, changed = 0
            var seen: [Int: Int] = [:]
            for step in [0, 20, 40, 60, 80, 100, 90, 70, 50, 30, 10, 50, 100, 0, 40] {
                let value = Double(step) / 100
                drags.append(scroll(to: value * (view.frame.height - clip.bounds.height)))
                off = max(off, abs((test.scrollView.verticalScroller?.doubleValue ?? 0) - value))
                let first = visibleLines().first?.offset ?? -1
                if let old = seen[step], old != first { changed += 1 }
                seen[step] = first
                spin(0.01)
            }
            print("        \(name): dragging the scroll bar by value: worst \(milliseconds(percentile(drags, 1))) ms, the bar was off by up to \(String(format: "%.4f", off))")
            if keepsLayout {
                expect("\(name): one place on the scroll bar always shows the same text", changed, 0)
            } else {
                print("        \(name): \(changed) places on the scroll bar showed other text the second time")
            }
        }
    }

    /// A key's time goes from just before the window gets the event until Core Animation has the
    /// drawn layers. GPUI's `handed over` time covers the same.
    func runTyping(_ file: URL) {
        guard let text = try? String(contentsOf: file, encoding: .utf8) else { return }
        let words = text.split(whereSeparator: \.isWhitespace).count
        guard words > 5000 else { return }
        let typed = Array("the lamp was on and the desk was clear so there was nothing left to do ")
        print("        in ms: total median / 95% / worst | processor time 95% | bridge, storage, layout, rest at 95% | work after the frame, median / 95%")
        let middle = text.range(of: "\n\n", range: text.index(text.startIndex, offsetBy: text.count / 2)..<text.endIndex)
        let long = String(repeating: "We walked along the river until the light was nearly gone. ", count: 91)
        let withLong = middle.map { text.replacingCharacters(in: $0, with: "\n\n\(long)\n\n") } ?? text
        for mode in [ViewMode.hidden, .faded] {
            for checksSpelling in [false, true] {
                for (place, part, text) in [
                    ("start", 0.02, text), ("middle", 0.5, text), ("end", 0.97, text), ("1,000-word paragraph", 0, withLong),
                ] {
                    open(text, mode, folder: file.deletingLastPathComponent())
                    view.isContinuousSpellCheckingEnabled = checksSpelling
                    view.isChecked = false
                    let whole = view.screenText as NSString
                    var paragraph = whole.paragraphRange(for: NSRange(location: Int(Double(whole.length) * part), length: 0))
                    while paragraph.length < 200, paragraph.end < whole.length {
                        paragraph = whole.paragraphRange(for: NSRange(location: paragraph.end, length: 0))
                    }
                    if place.hasPrefix("1,000") {
                        paragraph = whole.paragraphRange(for: whole.range(of: "We walked along the river"))
                    }
                    let space = whole.range(of: " ", range: NSRange(location: paragraph.location + paragraph.length / 2, length: paragraph.length / 2))
                    view.setSelectedRange(NSRange(location: space.location, length: 0))
                    view.scrollRangeToVisible(view.selectedRange())
                    spin(checksSpelling ? 1 : 0.4)
                    var total: [Double] = [], work: [Double] = [], bridge: [Double] = [], storage: [Double] = []
                    var layout: [Double] = [], rest: [Double] = [], later: [Double] = [], undrawn = 0
                    var isCovered = !test.window.occlusionState.contains(.visible)
                    for index in 0..<120 {
                        let character = String(typed[index % typed.count])
                        let down = event(.keyDown, character, code: Self.codes[character] ?? 0, [])
                        view.times = Times()
                        BlockFragment.drawCount = 0
                        let processor = threadTime()
                        let start = now()
                        test.window.sendEvent(down)
                        let handled = now()
                        test.window.displayIfNeeded()
                        CATransaction.flush()
                        let end = now()
                        let processorEnd = threadTime()
                        total.append(end - start)
                        work.append(processorEnd - processor)
                        bridge.append(view.times.bridge)
                        storage.append(view.times.storage)
                        layout.append(view.times.layout + end - handled)
                        rest.append(handled - start - view.times.bridge - view.times.storage - view.times.layout)
                        undrawn += BlockFragment.drawCount == 0 ? 1 : 0
                        isCovered = isCovered || !test.window.occlusionState.contains(.visible)
                        test.window.sendEvent(event(.keyUp, character, code: Self.codes[character] ?? 0, []))
                        spin(0.03 + Double(index * 7 % 17) / 1000)
                        later.append(threadTime() - processorEnd)
                    }
                    let split = [bridge, storage, layout, rest].map { milliseconds(percentile($0, 0.95)) }.joined(separator: ", ")
                    let name = "\(file.lastPathComponent), \(words) words, \(mode), \(place), spellcheck \(checksSpelling ? "on" : "off")"
                    print("        \(name): \(milliseconds(percentile(total, 0.5))) / \(milliseconds(percentile(total, 0.95))) / \(milliseconds(percentile(total, 1))) | \(milliseconds(percentile(work, 0.95))) | \(split) | \(milliseconds(percentile(later, 0.5))) / \(milliseconds(percentile(later, 0.95)))")
                    expect("\(name): every key drew, in a window in view", undrawn == 0 && !isCovered, "\(undrawn) keys drew nothing\(isCovered ? ", and the window was covered" : "")")
                    expect("\(name): 95% within 8 ms", percentile(total, 0.95) <= 0.008, "\(milliseconds(percentile(total, 0.95))) ms")
                    let isSame = (try? view.draft.page().text).map { NSString(string: $0).isEqual(to: view.screenText) } ?? false
                    if !isSame { expect("\(name): the text is right afterwards", false) }
                }
            }
        }
        print("        --keep-all-layout is \(DraftView.keepsAllLayout ? "on" : "off"). The screen changes \(test.window.screen?.maximumFramesPerSecond ?? 0) times a second. Low Power Mode is \(ProcessInfo.processInfo.isLowPowerModeEnabled ? "on" : "off"). Load averages: \(loads())")
    }

    /// AppKit corrects only keys that come through the app's own queue of events, so these do. Which
    /// words it corrects depends on the sentence.
    func runAutocorrect() {
        for mode in [ViewMode.hidden, .faded] {
            for (keys, wanted) in [
                ("We went to teh shop and teh park ", "to the shop and the park "),
                ("# We went to teh shop and teh park ", "to the shop and the park "),
                ("We *went* to teh shop and `teh` park ", "to the shop and `teh` park "),
                ("We went to teh shop and teh\r", "shop and the\n"),
            ] {
                open("", mode, corrects: true)
                test.window.makeKeyAndOrderFront(nil)
                spin(0.3)
                for key in keys.map(String.init) {
                    for type in [NSEvent.EventType.keyDown, .keyUp] {
                        let code = key == "\r" ? 36 : Self.codes[key.lowercased()] ?? 0
                        NSApp.postEvent(event(type, key, code: code, "W*#".contains(key) ? .shift : []), atStart: false)
                    }
                    spin(0.12)
                }
                spin(1)
                expect("\(mode): autocorrect after \(keys.debugDescription)", file.contains(wanted), file.debugDescription)
                shortcut("z")
                print("        \(view.refusals) edits refused. One undo gives \(file.debugDescription)")
            }
        }
    }
}
