import AppKit

extension SelfTest {
    func runChecks() {
        for mode in [ViewMode.hidden, .faded] {
            let name = "\(mode)"
            checkEditing(mode, name)
            checkInputMethods(mode, name)
            checkCorrections(mode, name)
        }
        checkEndsOfFormatting()
        checkFinishedFormatting()
        checkLargeSelection()
        checkMoving()
        checkTable()
        checkClipboard()
        checkLook()
        checkHiddenSelection()
        checkShift()
        checkMenus()
        checkReading()
        checkTableAtTop()
        checkCaseChanges()
        checkComposingLeavesNoTrace()
        checkStaleLook()
        checkReplaceAllUndo()
        checkMarkersAndTyping()
        checkNarrowWindow()
    }

    private func checkEditing(_ mode: ViewMode, _ name: String) {
        open("one two\n", mode)
        putCursor(after: "one")
        type(" more")
        expect("\(name): types in a paragraph", file, "one more two\n")
        press(.enter)
        expect("\(name): Enter splits a paragraph", file, "one more\n\n two\n")
        press(.backspace)
        press(.backspace)
        press(.backspace)
        shortcut("z")
        shortcut("z")
        shortcut("z")
        expect("\(name): undo goes back to the start", file, "one two\n")

        open("- one\n- two\n  - three\n", mode)
        putCursor(after: "three")
        press(.enter)
        type("four")
        expect("\(name): Enter in a nested list", file, "- one\n- two\n  - three\n  - four\n")
        press(.tab, .shift)
        expect("\(name): Shift+Tab in a nested list", file, "- one\n- two\n  - three\n- four\n")
        press(.tab)
        expect("\(name): Tab in a list", file, "- one\n- two\n  - three\n  - four\n")
        press(.enter)
        press(.enter)
        press(.enter)
        type("after")
        expect("\(name): Enter on empty items leaves the list", file, "- one\n- two\n  - three\n  - four\n\nafter\n")

        open("> one\n", mode)
        putCursor(after: "one")
        press(.enter)
        type("two")
        expect("\(name): Enter in a quote", file, "> one\n>\n> two\n")

        open("# Title\n\ntext\n", mode)
        putCursor(after: "Title")
        type("s")
        press(.enter)
        type("new")
        expect("\(name): Enter after a heading", file, "# Titles\n\nnew\n\ntext\n")
        if mode == .hidden {
            putCursor(before: "Titles")
            press(.backspace)
            expect("\(name): Backspace at a heading's start", file, "Titles\n\nnew\n\ntext\n")
        }

        open("one two\n", mode)
        putCursor(after: "one ")
        press(.enter, .shift)
        expect("\(name): Shift+Enter breaks the line", ["one\ntwo\n", "one \ntwo\n"].contains(file), file.debugDescription)
        press(.backspace, .option)
        press(.delete, .option)
        expect("\(name): deleting words stays in step", view.resyncs, 0)

        open("one two three\n", mode)
        putCursor(after: "two")
        press(.backspace, .command)
        expect("\(name): Cmd+Backspace", file, " three\n")
        press("k", code: 40, .control)
        expect("\(name): Ctrl+K", file, "\n")
        type("# x")
        expect("\(name): typing makes a heading", file, "# x\n")
        shortcut("0", [.command, .option])
        shortcut("8", [.command, .shift])
        expect("\(name): the list shortcut", file, "- x\n")
    }

    private func checkEndsOfFormatting() {
        func ends(_ name: String, _ text: String, _ mode: ViewMode, _ shown: String, after: String, before: String) {
            open(text, mode)
            putCursor(after: shown)
            type("x")
            expect("\(mode): typing after \(name)", file, after)
            open(text, mode)
            putCursor(before: shown)
            type("y")
            expect("\(mode): typing before \(name)", file, before)
        }
        ends("bold", "one **two** three", .hidden, "two", after: "one **twox** three", before: "one y**two** three")
        ends("a link", "a [b](c) d", .hidden, "b", after: "a [b](c)x d", before: "a y[b](c) d")
        ends("code", "a `b` c", .hidden, "b", after: "a `b`x c", before: "a y`b` c")
        ends("bold", "one **two** three", .faded, "**two**", after: "one **two**x three", before: "one y**two** three")

        open("one **two** three")
        putCursor(after: "one ")
        press(.right)
        press(.right)
        press(.right)
        type("x")
        expect("hidden: typing after arrows to the end of bold", file, "one **twox** three")
        shortcut("b")
        type("z")
        expect("hidden: Cmd+B turns bold off for what's next", file, "one **twox**z three")
    }

    private func checkFinishedFormatting() {
        open("")
        type("**word**")
        expect("hidden: finishing **word** shows it bold", view.screenText, "word")
        expect("hidden: finishing **word** keeps the source", file, "**word**")
        expect("hidden: the cursor is after it", view.selectedRange(), NSRange(location: 4, length: 0))
        let font = view.textStorage?.attribute(.font, at: 1, effectiveRange: nil) as? NSFont
        expect("hidden: the word's font is bold", font?.fontDescriptor.symbolicTraits.contains(.bold) ?? false)
        shortcut("z")
        print("        after one undo: \(file.debugDescription), on screen \(view.screenText.debugDescription)")
        for _ in 0..<8 { shortcut("z") }
        expect("hidden: undo takes it out again", file, "")
        for _ in 0..<9 { shortcut("z", [.command, .shift]) }
        expect("hidden: redo puts it back", file, "**word**")
    }

    private func checkLargeSelection() {
        let text = "# Head\n\n- one\n- two\n\n| A | B |\n|---|---|\n| c | d |\n\nend\n"
        for mode in [ViewMode.hidden, .faded] {
            func selectMost() -> DraftText? {
                open(text, mode)
                let start = offset("ead")
                view.setSelectedRange(NSRange(location: start, length: offset("d", after: "c") - start))
                let other = try? DraftText(fileText: text, mode: mode)
                _ = try? other?.select(selection: view.selected)
                return other
            }
            for (name, command) in [("format", Command.format(format: .bold)), ("delete", .backspace), ("type over", .type(text: "x"))] {
                guard let other = selectMost() else { continue }
                switch command {
                case .format: shortcut("b")
                case .backspace: press(.backspace)
                default: type("x")
                }
                _ = try? other.run(command: command)
                expect("\(mode): \(name) across a heading, list and table", file, (try? other.fileText()) ?? "")
                if name == "delete" { print("        leaves \(file.debugDescription)") }
                shortcut("z")
                expect("\(mode): undo of \(name)", file, text)
            }
        }
        open(text)
        view.selectAll(nil)
        press(.backspace)
        expect("hidden: select all and delete leaves nothing", file, "")
        shortcut("z")
        expect("hidden: undo of that", file, text)
    }

    private func offset(_ text: String, after: String) -> Int {
        let whole = view.screenText as NSString
        let start = NSMaxRange(whole.range(of: after))
        return NSMaxRange(whole.range(of: text, range: NSRange(location: start, length: whole.length - start)))
    }

    private func checkMoving() {
        let text = "one **two** [three](address) `four` five 👍🏽 é\n\n- six\n- **seven**\n\n> eight\n"
        open(text)
        view.setSelectedRange(NSRange(location: 0, length: 0))
        let whole = view.screenText as NSString
        var places: [Int] = []
        for _ in 0..<whole.length {
            press(.right)
            places.append(view.selectedRange().location)
            if places.last == whole.length { break }
        }
        var expected: [Int] = []
        var at = 0
        while at < whole.length {
            at = NSMaxRange(whole.rangeOfComposedCharacterSequence(at: at))
            expected.append(at)
        }
        expect("hidden: Right stops once at every letter", places, expected)
        places = []
        while view.selectedRange().location > 0, places.count < 500 {
            press(.left)
            places.append(view.selectedRange().location)
        }
        expect("hidden: Left does too", places, expected.dropLast().reversed() + [0])

        var words: [String] = []
        for _ in 0..<5 {
            let start = view.selectedRange().location
            press(.right, .option)
            words.append(whole.substring(with: NSRange(location: start, length: view.selectedRange().location - start)))
        }
        expect("hidden: Option+Right goes over words", words, ["one", " two", " three", " four", " five"])
        view.setSelectedRange(NSRange(location: 0, length: 0))
        var rows = [0]
        for _ in 0..<8 {
            press(.down)
            rows.append(view.selectedRange().location)
        }
        print("        Down goes to \(rows) of \(whole.length)")
        expect("hidden: Down never goes back", rows, rows.sorted())
        press(.left, [.shift, .option])
        press(.up, .shift)
        press(.right, [.shift, .command])
        expect("hidden: extending the selection stays in step", view.resyncs, 0)

        open("one\n\n| A | B |\n|---|---|\n| c | d |\n\nend\n")
        putCursor(after: "on")
        let table = NSRange(location: offset("A"), length: NSMaxRange((view.screenText as NSString).range(of: "d")) - offset("A"))
        for _ in 0..<3 { press(.down, .shift) }
        expect("hidden: Shift+Down takes in the whole table", view.selectedRange().end >= table.end)
        for _ in 0..<8 { press(.up, .shift) }
        expect("hidden: Shift+Up comes back out of it", view.selectedRange().end <= 3, "\(view.selectedRange())")
    }

    private func checkTable() {
        let text = "above the table here\n\n| Name | Colour | Note |\n|---|---|---|\n| kettle | blue | a longer note that goes on and on until it wraps |\n| bowl | red | x |\n\nbelow\n"
        open(text)
        savePicture("table")
        putCursor(after: "blue")
        type("ish")
        expect("hidden: typing in a cell", file, text.replacingOccurrences(of: "blue", with: "blueish"))
        press(.backspace)
        press(.backspace)
        press(.backspace)
        expect("hidden: deleting in a cell", file, text)
        putCursor(after: "Colo")
        var cells: [String] = []
        let whole = view.screenText as NSString
        for _ in 0..<4 {
            press(.down)
            cells.append(whole.substring(with: whole.paragraphRange(for: view.selectedRange())).trimmingCharacters(in: .newlines))
        }
        expect("hidden: Down stays in its column", cells, ["blue", "red", "", "below"])
        cells = []
        for _ in 0..<4 {
            press(.up)
            cells.append(whole.substring(with: whole.paragraphRange(for: view.selectedRange())).trimmingCharacters(in: .newlines))
        }
        expect("hidden: Up stays in its column", cells, ["", "red", "blue", "Colour"])
        putCursor(after: "bowl")
        press(.right)
        expect("hidden: Right goes to the next cell", view.selectedRange().location, offset("red"))
        let before = visibleLines()
        putCursor(after: "bowl")
        let edited = view.selectedRange().location
        let words = " with enough words to wrap over a few lines"
        type(words)
        spin(0.05)
        let after = visibleLines()
        savePicture("table-edited")
        let red = offset("red")
        let added = words.utf16.count
        let rowAbove = shift(before.filter { $0.offset < edited - 4 }, after.filter { $0.offset < edited - 4 })
        expect("hidden: a cell that grows leaves the rows above alone", rowAbove.most < 0.1, "\(rowAbove)")
        let top = after.first { $0.offset == red }?.y
        expect("hidden: the cells of its row keep one top", top == before.first { $0.offset == red - added }?.y, "\(String(describing: top))")
        let belowBefore = before.last?.y ?? 0, belowAfter = after.last?.y ?? 0
        expect("hidden: the text below goes down with the row", belowAfter > belowBefore + 20, "\(belowBefore) \(belowAfter)")
        press(.enter)
        print("        Enter in a cell gives \(file.debugDescription)")
        shortcut("/")
        savePicture("table-faded")
        expect("faded: the table is shown with its symbols", view.screenText.contains("|---|---|---|"))
        putCursor(after: "blue")
        type("r")
        expect("faded: typing in a cell", file.contains("| bluer |"))
    }

    private func checkInputMethods(_ mode: ViewMode, _ name: String) {
        let nowhere = NSRange(location: NSNotFound, length: 0)
        open("one **two** three\n", mode)
        putCursor(after: "one ")
        view.setMarkedText("あ", selectedRange: NSRange(location: 1, length: 0), replacementRange: nowhere)
        view.setMarkedText("あめ", selectedRange: NSRange(location: 2, length: 0), replacementRange: nowhere)
        expect("\(name): unfinished text shows", view.screenText.hasPrefix("one あめ"))
        expect("\(name): and isn't in the draft", file, "one **two** three\n")
        view.insertText("雨", replacementRange: nowhere)
        expect("\(name): finished text is in the draft", file, "one 雨**two** three\n")
        shortcut("z")
        expect("\(name): one undo takes it out", file, "one **two** three\n")

        view.setMarkedText("か", selectedRange: NSRange(location: 1, length: 0), replacementRange: nowhere)
        view.setMarkedText("", selectedRange: NSRange(location: 0, length: 0), replacementRange: nowhere)
        expect("\(name): giving up leaves the draft", file, "one **two** three\n")

        select("three")
        view.setMarkedText("さん", selectedRange: NSRange(location: 2, length: 0), replacementRange: nowhere)
        view.setMarkedText("", selectedRange: NSRange(location: 0, length: 0), replacementRange: nowhere)
        expect("\(name): giving up brings the selection back", view.selectedRange(), (view.screenText as NSString).range(of: "three"))
        view.setMarkedText("さん", selectedRange: NSRange(location: 2, length: 0), replacementRange: nowhere)
        view.insertText("三", replacementRange: nowhere)
        expect("\(name): replacing a selection", file, "one **two** 三\n")
        view.setMarkedText("よん", selectedRange: NSRange(location: 2, length: 0), replacementRange: nowhere)
        view.unmarkText()
        expect("\(name): leaving an input method keeps its text", file, "one **two** 三よん\n")

        open("- cafe\n", mode)
        putCursor(after: "cafe")
        let end = view.selectedRange().location
        view.insertText("é", replacementRange: NSRange(location: end - 1, length: 1))
        expect("\(name): an accent from press-and-hold", file, "- café\n")

        open("one\n\n", mode)
        view.setSelectedRange(NSRange(location: (view.screenText as NSString).length, length: 0))
        view.setMarkedText("に", selectedRange: NSRange(location: 1, length: 0), replacementRange: nowhere)
        show()
        let line = visibleLines().last
        view.insertText("二", replacementRange: nowhere)
        show()
        expect("\(name): composing on an empty last line", file.contains("二"), file)
        expect("\(name): and its line stays put when it's finished", visibleLines().last?.y ?? 0, line?.y ?? -1)
    }

    private func checkCorrections(_ mode: ViewMode, _ name: String) {
        open("She said x and `y z` here\n\n", mode, corrects: true)
        putCursor(after: "said ")
        type("\"hi\" ", pause: 0.06)
        spin(0.4)
        expect("\(name): smart quotes", file, "She said “hi” x and `y z` here\n\n")
        shortcut("z")
        print("        after one undo: \(file.debugDescription)")
        view.setSelectedRange(NSRange(location: (view.screenText as NSString).length, length: 0))
        type("wait -- no ", pause: 0.06)
        spin(0.4)
        expect("\(name): smart dashes", file.contains("wait — no"), file)
        putCursor(after: "y")
        type("\"--", pause: 0.06)
        spin(0.4)
        expect("\(name): none in code", file.contains("y\"--"), file)

        if let (short, long) = NSSpellChecker.shared.userReplacementsDictionary.first(where: { $0.key.allSatisfy(\.isLetter) }) {
            open("\n", mode, corrects: true)
            type(short + " ", pause: 0.06)
            spin(0.4)
            expect("\(name): text replacement from System Settings", file.contains(long), "it stayed as typed")
        } else {
            print("skipped \(name): text replacement, because System Settings has none made of letters")
        }

        open("a kettel here\n", mode, corrects: true)
        select("kettel")
        final class Sender: NSControl {
            override func selectedCell() -> NSCell? { NSCell(textCell: "kettle") }
        }
        view.changeSpelling(Sender())
        expect("\(name): a spelling fix from the menu", file, "a kettle here\n")

        open("cat **cat** `cat` [cat](cat)\n\n- cat\n\n| cat | b |\n|---|---|\n| c | cat |\n", mode)
        let item = NSMenuItem()
        item.tag = NSTextFinder.Action.showReplaceInterface.rawValue
        view.performTextFinderAction(item)
        spin(0.3)
        func fields(_ view: NSView) -> [NSTextField] {
            ((view as? NSTextField).map { [$0] } ?? []) + view.subviews.flatMap(fields)
        }
        let editable = (test.scrollView.findBarView.map(fields) ?? []).filter(\.isEditable)
        let shared = NSPasteboard(name: .find)
        let old = shared.string(forType: .string)
        for (field, text) in zip(editable, ["cat", "mouse"]) {
            field.stringValue = text
            field.sendAction(field.action, to: field.target)
            NotificationCenter.default.post(name: NSControl.textDidChangeNotification, object: field)
        }
        spin(0.4)
        let isAddress = mode == .faded
        let count = view.screenText.components(separatedBy: "cat").count - 1
        item.tag = NSTextFinder.Action.replaceAll.rawValue
        view.performTextFinderAction(item)
        spin(0.3)
        expect("\(name): replace all \(count)", file, "mouse **mouse** `mouse` [mouse](\(isAddress ? "mouse" : "cat"))\n\n- mouse\n\n| mouse | b |\n|---|---|\n| c | mouse |\n")
        shared.clearContents()
        if let old { shared.setString(old, forType: .string) }
    }

    private func checkClipboard() {
        open("# Head\n\none **two** three\n")
        select("two")
        shortcut("c")
        expect("hidden: copy puts markdown on the clipboard", view.pasteboard.string(forType: .string) ?? "", "**two**")
        putCursor(after: "three")
        shortcut("v")
        expect("hidden: paste reads it", file, "# Head\n\none **two** three**two**\n")
        select("one ")
        shortcut("x")
        expect("hidden: cut", file, "# Head\n\n**two** three**two**\n")
        view.pasteboard.clearContents()
        view.pasteboard.setString("- a\n- b", forType: .string)
        view.setSelectedRange(NSRange(location: (view.screenText as NSString).length, length: 0))
        shortcut("v")
        expect("hidden: pasted markdown is a list", file.hasSuffix("- a\n- b\n") || file.hasSuffix("- a\n- b"), file)

        open("one two three\n")
        let drop = Drag(text: "**x** ", window: test.window, at: point(offset("three")), source: nil)
        expect("hidden: the view takes text that's dragged", view.registeredDraggedTypes, [.string])
        expect("hidden: and copies it", view.draggingEntered(drop) == .copy && view.draggingUpdated(drop) == .copy)
        expect("hidden: a drop goes through the draft", view.prepareForDragOperation(drop) && view.performDragOperation(drop))
        view.concludeDragOperation(drop)
        expect("hidden: and lands as markdown", file, "one two **x** three\n")
        select("one ")
        let move = Drag(text: "one ", window: test.window, at: point(offset("three")), source: view)
        _ = view.performDragOperation(move)
        expect("hidden: dragging moves text", file, "two **x** one three\n")
    }

    private func checkLook() {
        guard let every = drafts.first(where: { $0.lastPathComponent.contains("every") }),
            let text = try? String(contentsOf: every, encoding: .utf8)
        else { return }
        for mode in [ViewMode.hidden, .faded] {
            open(text, mode)
            test.window.setContentSize(NSSize(width: 760, height: 1700))
            spin(0.1)
            savePicture("every-block-\(mode)")
        }
        open("- one\n- two")
        view.setSelectedRange(NSRange(location: 7, length: 0))
        press(.enter)
        spin(0.1)
        savePicture("empty-item-at-the-end")
        type("three")
        expect("hidden: Enter in a list at the very end", file, "- one\n- two\n- three")
    }

    private func checkHiddenSelection() {
        open("a **b** c\n", .faded)
        view.setSelectedRange(NSRange(location: 2, length: 2))
        shortcut("/")
        press(.backspace)
        expect("symbols selected before they're hidden aren't deleted", file, "a**b** c\n")
    }

    private func checkShift() {
        guard let long = drafts.first(where: { $0.lastPathComponent.contains("10k") }),
            let text = try? String(contentsOf: long, encoding: .utf8)
        else {
            print("skipped the check for text that shifts, because no draft is called 10k")
            return
        }
        for mode in [ViewMode.hidden, .faded] {
            open(text, mode)
            view.setSelectedRange(NSRange(location: (view.screenText as NSString).length / 2, length: 0))
            view.scrollRangeToVisible(view.selectedRange())
            spin(0.1)
            let start = visibleLines()
            let middle = start[start.count / 2].offset
            var worst: CGFloat = 0
            for line in start.dropFirst(2).dropLast(3) {
                view.setSelectedRange(NSRange(location: line.offset + 1, length: 0))
                show()
                worst = max(worst, shift(start, visibleLines()).most)
            }
            expect("\(mode): moving the cursor shifts nothing (\(start.count) lines)", worst < 0.01, "\(worst) points")
            view.setSelectedRange(NSRange(location: middle, length: 200))
            show()
            spin(0.05)
            expect("\(mode): selecting shifts nothing", shift(start, visibleLines()).most < 0.01)

            view.setSelectedRange(NSRange(location: middle + 3, length: 0))
            let before = visibleLines()
            type("i")
            spin(0.05)
            let after = visibleLines()
            let above = shift(before.filter { $0.offset < middle }, after.filter { $0.offset < middle })
            expect("\(mode): typing leaves the lines above alone (\(above.count) lines)", above.most < 0.01, "\(above)")
            shortcut("b")
            shortcut("z")
            shortcut("z")
            spin(0.05)
            expect("\(mode): undoing it puts everything back", shift(before, visibleLines()).most < 0.01)

            for place in ["the cursor in view", "the cursor out of view"] {
                if place.hasSuffix("out of view") {
                    view.setSelectedRange(NSRange(location: 10, length: 0))
                }
                let other = mode == .hidden ? "faded" : "hidden"
                let top = place.hasSuffix("out of view") ? nil : view.top(at: view.selectedRange().location)
                let whole = view.screenText as NSString
                let firstWords = whole.substring(with: NSRange(location: visibleLines()[1].offset, length: 12))
                shortcut("/")
                show()
                spin(0.1)
                if let top {
                    let moved = abs((view.top(at: view.selectedRange().location) ?? .infinity) - top)
                    expect("\(mode) to \(other), \(place): its line stays within a point", moved <= 1, "it moved \(moved)")
                } else {
                    let shown = visibleLines()
                    let range = NSRange(location: shown[0].offset, length: shown[shown.count - 1].offset - shown[0].offset)
                    let isThere = (view.screenText as NSString).substring(with: range).contains(firstWords)
                    print("        \(mode) to \(other), \(place): the first full line's words are \(isThere ? "still" : "no longer") in the window")
                }
                shortcut("/")
                spin(0.1)
                if let top {
                    let moved = abs((view.top(at: view.selectedRange().location) ?? .infinity) - top)
                    expect("\(other) to \(mode), \(place): and comes back", moved <= 1, "it moved \(moved)")
                }
            }

            view.setSelectedRange(NSRange(location: (view.screenText as NSString).length / 4, length: 0))
            view.scrollRangeToVisible(NSRange(location: (view.screenText as NSString).length * 3 / 4, length: 0))
            spin(0.1)
            let far = visibleLines()
            let words = String(repeating: "longer ", count: 40)
            view.run(.paste(text: words), showsCursor: false)
            show()
            spin(0.1)
            let moved = shift(far, visibleLines(), from: 0, by: words.utf16.count)
            expect("\(mode): an edit far above that adds lines doesn't move the window's text", moved.count > 5 && moved.most < 0.6, "\(moved)")
        }
    }

    private func checkMenus() {
        open("Some words here\n")
        select("words")
        func titles(_ menu: NSMenu) -> [String] {
            menu.items.filter { !$0.isSeparatorItem }.map { item in
                item.title + (item.submenu.map { " {" + titles($0).joined(separator: ", ") + "}" } ?? "")
            }
        }
        let place = point(offset("words") + 2)
        let event = NSEvent.mouseEvent(
            with: .rightMouseDown, location: place, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
            windowNumber: test.window.windowNumber, context: nil, eventNumber: 0, clickCount: 1, pressure: 1)
        if let menu = event.flatMap(view.menu(for:)) {
            menu.update()
            let shown = titles(menu)
            print("        right-click menu: \(shown.joined(separator: " | "))")
            expect("no Layout Orientation in the right-click menu", !shown.joined().contains("Layout Orientation"))
            expect("no Writing Tools in the right-click menu", !shown.joined().localizedCaseInsensitiveContains("writing tools"))
        }
        if let edit = NSApp.mainMenu?.items.first(where: { $0.title == "Edit" })?.submenu {
            edit.update()
            print("        Edit menu: \(titles(edit).joined(separator: " | "))")
        }
        expect("writingToolsBehavior is none", view.writingToolsBehavior == .none)
        view.uppercaseWord(nil)
        print("        Transformations > Make Upper Case gives \(file.debugDescription)")
        select("WORDS")
        view.setSelectedRange(NSRange(location: 2, length: 0))
        view.transpose(nil)
        print("        Ctrl+T gives \(file.debugDescription)")
        expect("those stay in step", view.resyncs, 0)
    }

    private func checkReading() {
        open("# Head\n\none **two** three\n\n- item\n")
        expect("VoiceOver's text is the visible text", view.accessibilityValue() ?? "", view.screenText)
        putCursor(after: "two")
        expect("VoiceOver's selection is the cursor", view.accessibilitySelectedTextRange(), view.selectedRange())
        let range = (view.screenText as NSString).range(of: "two")
        expect("VoiceOver reads a word", view.accessibilityString(for: range) ?? "", "two")
        let frame = view.accessibilityFrame(for: range)
        let rect = view.firstRect(forCharacterRange: range, actualRange: nil)
        expect("and knows where it is", abs(frame.midX - rect.midX) < 2 && abs(frame.midY - rect.midY) < 8, "\(frame) \(rect)")
        view.setAccessibilitySelectedTextRange(NSRange(location: 0, length: 0))
        type("x")
        expect("a selection from VoiceOver is where typing goes", file.hasPrefix("# xHead"), file)
        expect("TextKit 2 is still active", view.isTextKit2)
    }

    /// Whether anything dark is drawn in a part of the visible page.
    private func hasInk(x: Range<CGFloat>, y: Range<CGFloat>) -> Bool {
        guard let content = test.window.contentView, let bitmap = content.bitmapImageRepForCachingDisplay(in: content.bounds)
        else { return false }
        content.cacheDisplay(in: content.bounds, to: bitmap)
        let scale = CGFloat(bitmap.pixelsWide) / content.bounds.width
        for row in Int(max(0, y.lowerBound) * scale)..<min(bitmap.pixelsHigh, Int(y.upperBound * scale)) {
            for column in Int(x.lowerBound * scale)..<min(bitmap.pixelsWide, Int(x.upperBound * scale)) {
                if let color = bitmap.colorAt(x: column, y: row), color.redComponent < 0.6 { return true }
            }
        }
        return false
    }

    private func scroll(to y: CGFloat) {
        test.scrollView.contentView.scroll(to: NSPoint(x: 0, y: y))
        test.scrollView.reflectScrolledClipView(test.scrollView.contentView)
        show()
        spin(0.03)
    }

    private func checkTableAtTop() {
        let long = (0..<60).map { "w\($0)" }.joined(separator: " ")
        let tail = String(repeating: "tail\n\n", count: 80)
        for (name, cell) in [("a row", "left text"), ("a tall row", long)] {
            open("word\n\nword\n\n| a | b | c |\n|---|---|---|\n| \(cell) | mid | right |\n| x | y | z |\n\n" + tail)
            show()
            let first = offset(cell.components(separatedBy: " ")[0])
            let start = view.top(at: first) ?? 0
            let end = view.top(at: offset("x")) ?? 0
            var missing: [CGFloat] = []
            for past in stride(from: CGFloat(-3), to: end - start - 20, by: 7) {
                scroll(to: 0)
                scroll(to: start + past)
                if !hasInk(x: 95..<250, y: 0..<(end - start - past)) { missing.append(past) }
            }
            expect("hidden: \(name) at the top of the window shows its first cell", missing, [])
        }
        savePicture("row-at-the-top")

        let rows = (0..<900).map { "| a\($0) | b | c |\n" }.joined()
        open("| A | B | C |\n|---|---|---|\n\(rows)\nend\n")
        for (place, name) in [("A", "the header"), ("a450", "row 450")] {
            putCursor(after: place)
            show()
            let start = now()
            type("x")
            show()
            let took = now() - start
            print("        one letter in \(name) of a 900-row table took \(Int(took * 1000)) ms")
            expect("a letter in \(name) of a 900-row table takes under 0.5 s", took < 0.5)
        }
        expectFresh("a table after typing in its header")
    }

    private func checkCaseChanges() {
        let all = "see [the guide](https://x.y/z) now, **bold** `code`\n\n- one\n- two *it*\n\n| a | b |\n|---|---|\n| c | d |\n\nend\n"
        let upper = "SEE [THE GUIDE](https://x.y/z) NOW, **BOLD** `code`\n\n- ONE\n- TWO *IT*\n\n| A | B |\n|---|---|\n| C | D |\n\nEND\n"
        open(all)
        view.selectAll(nil)
        view.uppercaseWord(nil)
        expect("hidden: Make Upper Case keeps the markdown", file, upper)
        open(all)
        view.selectAll(nil)
        view.capitalizeWord(nil)
        expect("hidden: Capitalize keeps the markdown", file, "See [The Guide](https://x.y/z) Now, **Bold** `code`\n\n- One\n- Two *It*\n\n| A | B |\n|---|---|\n| C | D |\n\nEnd\n")
        open(upper)
        view.selectAll(nil)
        view.lowercaseWord(nil)
        expect("hidden: Make Lower Case keeps the markdown", file, all)
        open("a **bold** word\n")
        select("bold wo")
        view.uppercaseWord(nil)
        expect("hidden: Make Upper Case on part of bold", file, "a **BOLD** WOrd\n")
        open("un**believ**able\n")
        view.selectAll(nil)
        view.capitalizeWord(nil)
        expect("hidden: Capitalize inside a word", file, "Un**believ**able\n")
        open("die straße **hier**\n")
        view.selectAll(nil)
        view.uppercaseWord(nil)
        expect("hidden: letters that get longer", file, "DIE STRASSE **HIER**\n")

        let service = NSPasteboard.withUniqueName()
        service.setString("REWRITTEN", forType: .string)
        open(all)
        view.selectAll(nil)
        _ = view.readSelection(from: service)
        expect("hidden: a service can't write over formatted text", file, all)
        expect("and isn't offered for it", view.validRequestor(forSendType: .string, returnType: .string) == nil)
        open("one two three\n")
        select("two")
        _ = view.readSelection(from: service)
        expect("hidden: a service can write over plain words", file, "one REWRITTEN three\n")
    }

    /// The look of every character and the place of every paragraph.
    private func look(of view: DraftView) -> [String] {
        var found: [String] = []
        view.textStorage?.enumerateAttributes(in: NSRange(location: 0, length: view.screenText.utf16.count)) { attributes, range, _ in
            let paragraph = attributes[.paragraphStyle] as? NSParagraphStyle
            let info = attributes[.block] as? BlockInfo
            let font = attributes[.font] as? NSFont
            let text = (view.screenText as NSString).substring(with: range).debugDescription
            let lines = [paragraph?.headIndent, paragraph?.tailIndent, paragraph?.minimumLineHeight, paragraph?.paragraphSpacingBefore, paragraph?.paragraphSpacing]
            let row = info?.row.map { "\(info?.column ?? 0) of \($0.columns)" } ?? "-"
            found.append("\(text) \(font?.fontName ?? "") \(font?.pointSize ?? 0) \(attributes[.foregroundColor] ?? "") \(lines.map { $0 ?? 0 }) \(info?.markers.map(\.text) ?? []) \(row)")
        }
        let layout = view.draftLayout
        layout.ensureLayout(for: layout.documentRange)
        layout.enumerateTextLayoutFragments(from: nil, options: [.ensuresLayout]) {
            found.append("\($0.layoutFragmentFrame)")
            return true
        }
        return found
    }

    /// Edits have to leave the look that opening the same text gives.
    private func expectFresh(_ name: String) {
        guard let fresh = try? DraftView(fileText: file, mode: view.mode, folder: nil) else { return }
        fresh.setSelectedRange(view.selectedRange())
        let (has, wanted) = (look(of: view), look(of: fresh))
        let wrong = zip(has, wanted).first { $0 != $1 }
        expect("\(name) looks as if it was just opened", has == wanted, "\(wrong?.0 ?? "\(has.count)")\n        and not\n          \(wrong?.1 ?? "\(wanted.count)")")
    }

    private func compose(_ finished: String) {
        let nowhere = NSRange(location: NSNotFound, length: 0)
        view.setMarkedText("か", selectedRange: NSRange(location: 1, length: 0), replacementRange: nowhere)
        if finished.isEmpty {
            view.setMarkedText("", selectedRange: NSRange(location: 0, length: 0), replacementRange: nowhere)
        } else {
            view.insertText(finished, replacementRange: nowhere)
        }
    }

    private func checkComposingLeavesNoTrace() {
        for (text, place) in [
            ("one\n\ntwo\n\nthree\n", 4), ("one\n\n# head\n", 4), ("x\n\n| a | b |\n|---|---|\n| c | d |\n\nend\n", 3), ("- one\n- two\n", 4),
            ("# one\n\ntwo\n", 4),
        ] {
            for (finished, name) in [("", "cancelled"), ("漢", "finished")] {
                open(text)
                view.setSelectedRange(NSRange(location: place, length: 0))
                compose(finished)
                expectFresh("hidden: text \(name) at \(place) in \(text.debugDescription)")
            }
        }
    }

    private func checkStaleLook() {
        open("# Head\n\nb", .faded)
        view.setSelectedRange(NSRange(location: 7, length: 0))
        press(.backspace)
        expectFresh("faded: a blank line deleted after a heading")
        open("a\n\n\nb\n", .faded)
        view.setSelectedRange(NSRange(location: 2, length: 1))
        press(.enter)
        expectFresh("faded: Enter over a line break")
        open("a\n\nb\n")
        view.setSelectedRange(NSRange(location: 1, length: 0))
        press(.enter, .shift)
        press(.enter)
        expectFresh("hidden: Enter on a blank line above another")
        for (text, range) in [("- a\n- b\n", NSRange(location: 0, length: 1)), ("one\n\ntwo\n", NSRange(location: 0, length: 0))] {
            for finished in ["", "漢"] {
                open(text)
                view.setSelectedRange(range)
                compose(finished)
                expect("hidden: composing \(finished) at the start of \(text.debugDescription) leaves no gap", view.top(at: 0) ?? -1, Tokens.pageMargin)
                expectFresh("hidden: composing \(finished) at the start of \(text.debugDescription)")
            }
        }
        open("| a | b |\n|---|---|\n| c | d |\n\ne\n", .faded)
        view.setSelectedRange((view.screenText as NSString).range(of: "|---|---|"))
        compose("")
        expectFresh("faded: text cancelled over a table's separator")
        open("a\n\n| a | b |\n|---|---|\n| c | d |\n", .faded)
        view.selectAll(nil)
        compose("")
        expectFresh("faded: text cancelled over everything")
    }

    private func checkReplaceAllUndo() {
        let text = "cat **cat** cat\n"
        open(text)
        let whole = view.screenText as NSString
        let ranges = [0, 4, 8].map { NSValue(range: NSRange(location: $0, length: 3)) }
        _ = view.shouldChangeText(inRanges: ranges, replacementStrings: ranges.map { _ in "mouse" })
        expect("replace all changes \(whole.length) characters", file, "mouse **mouse** mouse\n")
        shortcut("z")
        expect("one undo takes back replace all", file, text)
    }

    private func checkMarkersAndTyping() {
        open("- one\n\n1. two\n")
        show()
        for word in ["one", "two"] {
            let top = view.top(at: offset(word)) ?? 0
            expect("the marker of \(word) is drawn", hasInk(x: 95..<127, y: top..<top + 31))
        }

        open("one\n\n# Head\n")
        putCursor(before: "Head")
        let size = Tokens.textSize * Tokens.heading(1).size
        expect("typing at the start of a heading has its font", (view.typingAttributes[.font] as? NSFont)?.pointSize ?? 0, size)

        open("one\n")
        putCursor(after: "one")
        type("a")
        spin(1.3)
        type("b")
        shortcut("z")
        expect("a pause in typing starts a new undo step", file, "onea\n")

        open("one **two** three\n")
        select("two")
        view.pasteboard.clearContents()
        shortcut("x")
        expect("cut puts markdown on the clipboard", view.pasteboard.string(forType: .string) ?? "", "**two**")
    }

    private func checkNarrowWindow() {
        open("Some words that are long enough to need more than one line in a window this narrow.\n\n| a | b |\n|---|---|\n| c | right |\n\nend\n")
        test.window.setContentSize(NSSize(width: 480, height: 700))
        spin(0.05)
        savePicture("narrow")
        let visible = test.scrollView.contentView.bounds.width
        let origin = view.textContainerOrigin.x
        var right: CGFloat = 0
        view.draftLayout.enumerateTextLayoutFragments(from: nil, options: [.ensuresLayout]) { fragment in
            for line in fragment.textLineFragments {
                right = max(right, origin + fragment.layoutFragmentFrame.minX + line.typographicBounds.maxX)
            }
            return true
        }
        expect("a narrow window shows whole lines", right <= visible - 20, "a line goes to \(right) of \(visible)")
        test.window.setContentSize(NSSize(width: 760, height: 700))
        spin(0.05)
        expectFresh("a window made narrow and wide again")
    }

    /// Brings the window to the front, which takes the keyboard, so it only runs while nobody uses
    /// the Mac.
    func runMouse() {
        func idle() -> Double {
            CGEventSource.secondsSinceLastEventType(.combinedSessionState, eventType: CGEventType(rawValue: ~0)!)
        }
        guard idle() > 60 else {
            expect("nobody used this Mac in the last minute, so that clicks can be tested", false)
            return
        }
        let front = NSWorkspace.shared.frontmostApplication
        defer { front?.activate() }
        open("one two three\n\n| A | B |\n|---|---|\n| cc | dd |\n\nend here\n")
        NSApp.activate()
        test.window.makeKeyAndOrderFront(nil)
        spin(0.5)
        expect("the window is in front, so that clicks reach it", NSApp.isActive && test.window.isKeyWindow, "is the screen locked?")
        view.takesFirstClick = !NSApp.isActive
        click(point(5))
        expect("a click puts the cursor there", view.selectedRange(), NSRange(location: 5, length: 0))
        type("x")
        expect("and typing goes there", String(file.prefix(8)), "one txwo")
        click(point(6))
        type("y")
        shortcut("z")
        expect("a click where the cursor is starts a new undo step", String(file.prefix(8)), "one txwo")
        click(point(5), count: 2)
        expect("a double click selects a word", (view.screenText as NSString).substring(with: view.selectedRange()), "txwo")
        for cell in ["A", "B", "cc", "dd"] {
            click(point(offset(cell)))
            expect("a click in cell \(cell)", view.selectedRange().location, offset(cell))
        }
        click(point(offset("cc") + 1), count: 2)
        expect("a double click in a cell", (view.screenText as NSString).substring(with: view.selectedRange()), "cc")
        click(point(0), to: point(8))
        expect("a drag selects", view.selectedRange(), NSRange(location: 0, length: 8))
        click(point(8))
        click(point(4), to: point(offset("here")))
        expect("a drag over the table", view.selectedRange(), NSRange(location: 4, length: offset("here") - 4))
        savePicture("table-selected")
        expect("the mouse stays in step", view.selectedRange(), NSRange(view.selected))
        expect("the mouse causes no resyncs", view.resyncs, 0)
    }
}

/// A drag that comes from this process, without the system's drag session.
final class Drag: NSObject, NSDraggingInfo {
    let draggingPasteboard = NSPasteboard.withUniqueName()
    let draggingDestinationWindow: NSWindow?
    let draggingLocation: NSPoint
    let draggingSource: Any?

    init(text: String, window: NSWindow, at place: NSPoint, source: Any?) {
        draggingDestinationWindow = window
        draggingLocation = place
        draggingSource = source
        draggingPasteboard.clearContents()
        draggingPasteboard.setString(text, forType: .string)
    }

    var draggingSourceOperationMask: NSDragOperation { draggingSource == nil ? .copy : [.copy, .move] }
    var draggedImageLocation: NSPoint { draggingLocation }
    var draggedImage: NSImage? { nil }
    var draggingSequenceNumber: Int { 1 }
    var draggingFormation = NSDraggingFormation.none
    var animatesToDestination = false
    var numberOfValidItemsForDrop = 1
    var springLoadingHighlight: NSSpringLoadingHighlight { .none }

    func slideDraggedImage(to screenPoint: NSPoint) {}
    func resetSpringLoading() {}
    func enumerateDraggingItems(
        options: NSDraggingItemEnumerationOptions, for view: NSView?, classes: [AnyClass],
        searchOptions: [NSPasteboard.ReadingOptionKey: Any],
        using block: @escaping (NSDraggingItem, Int, UnsafeMutablePointer<ObjCBool>) -> Void
    ) {}
}
