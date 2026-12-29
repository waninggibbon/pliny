import AppKit

extension NSRange {
    init(_ range: TextRange) {
        self.init(location: range.location, length: range.length)
    }

    init(_ selection: TextSelection) {
        let start = min(selection.anchor, selection.head)
        self.init(location: start, length: max(selection.anchor, selection.head) - start)
    }

    var end: Int { location + length }
    var bridged: TextRange { TextRange(location: location, length: length) }
}

/// Where the time of a key press went, in seconds.
struct Times {
    var bridge = 0.0
    var storage = 0.0
    var layout = 0.0
}

func now() -> Double {
    Double(DispatchTime.now().uptimeNanoseconds) / 1e9
}

/// TextKit forgets the layout of all but 2,000 paragraphs in a simple container. In any other, it
/// keeps all of them.
private final class SteadyContainer: NSTextContainer {
    override var isSimpleRectangularTextContainer: Bool { false }
}

/// Shows the visible text of a draft. `DraftText` decides what every edit does.
final class DraftView: NSTextView {
    /// Who asked for the change that `shouldChangeText` is about.
    private enum Source {
        case typing
        case correction
        case command(Command)
        /// Find, Services, the menus and anything else in AppKit.
        case other
    }

    /// Unfinished text from an input method. The draft doesn't have it yet.
    private struct Composition {
        /// What it replaces, in the draft's own text.
        let range: NSRange
        let original: NSAttributedString
    }

    /// Set before a view is made.
    static var keepsAllLayout = false

    let draft: DraftText
    let look = Look()
    let draftLayout = DraftLayout()
    private let contentStorage = NSTextContentStorage()
    private var blocks: [StyledBlock] = []
    private(set) var mode: ViewMode
    /// The selection that the draft has.
    private(set) var selected = TextSelection(anchor: 0, head: 0)
    /// The length of the draft's text, which leaves out a composition.
    private var draftLength = 0

    var isChecked = true
    var keepsLayout = true
    private(set) var resyncs = 0
    private(set) var refusals = 0
    private(set) var lastOutcome = Outcome.done
    var times = Times()
    var onProblem: (String) -> Void = { _ in }

    private var source = Source.other
    private var isAsked = false
    private var isApplying = false
    private var editDepth = 0
    private var allowed: (update: Update, place: Int, start: Double)?
    private var composition: Composition?
    private var lastCommand = "open"
    /// Where Up and Down try to stay.
    private var columnX: CGFloat?
    private var pause: Timer?
    /// A place in the first visible block, and its distance from the top of the visible part.
    private var anchor: (offset: Int, top: CGFloat)?

    init(fileText: String, mode: ViewMode, folder: URL?) throws {
        draft = try DraftText(fileText: fileText, mode: mode)
        self.mode = mode
        look.mode = mode
        look.folder = folder
        let size = CGSize(width: Tokens.columnWidth, height: 0)
        let container = Self.keepsAllLayout ? SteadyContainer(size: size) : NSTextContainer(size: size)
        container.lineFragmentPadding = 0
        draftLayout.textContainer = container
        draftLayout.delegate = draftLayout
        contentStorage.addTextLayoutManager(draftLayout)
        contentStorage.primaryTextLayoutManager = draftLayout
        super.init(frame: CGRect(x: 0, y: 0, width: 760, height: 800), textContainer: container)

        minSize = .zero
        maxSize = CGSize(width: CGFloat.greatestFiniteMagnitude, height: .greatestFiniteMagnitude)
        isVerticallyResizable = true
        isHorizontallyResizable = false
        autoresizingMask = [.width]
        container.widthTracksTextView = false
        backgroundColor = Tokens.page
        insertionPointColor = Tokens.link
        isRichText = false
        importsGraphics = false
        usesFontPanel = false
        usesRuler = false
        allowsUndo = false
        smartInsertDeleteEnabled = false
        isAutomaticLinkDetectionEnabled = false
        isAutomaticDataDetectionEnabled = false
        isContinuousSpellCheckingEnabled = true
        isGrammarCheckingEnabled = false
        isAutomaticSpellingCorrectionEnabled = true
        isAutomaticQuoteSubstitutionEnabled = true
        isAutomaticDashSubstitutionEnabled = true
        isAutomaticTextReplacementEnabled = true
        writingToolsBehavior = .none
        allowedWritingToolsResultOptions = []
        inlinePredictionType = .no
        mathExpressionCompletionType = .no
        usesFindBar = true
        isIncrementalSearchingEnabled = true
        updateDragTypeRegistration()
        load(try draft.page())
    }

    required init?(coder: NSCoder) {
        nil
    }

    var isTextKit2: Bool { textLayoutManager === draftLayout }
    var screenText: String { storage.string }
    private var storage: NSTextStorage { contentStorage.textStorage ?? NSTextStorage() }

    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        let width = min(Tokens.columnWidth, max(newSize.width - Tokens.sideMargin * 2, Tokens.indent * 4))
        let margin = max(Tokens.sideMargin, ((newSize.width - width) / 2).rounded())
        let inset = NSSize(width: margin, height: Tokens.pageMargin)
        if textContainerInset != inset {
            textContainerInset = inset
        }
        if look.columnWidth != width {
            look.columnWidth = width
            textContainer?.size.width = width
            restyle(0..<blocks.count)
            keepLayout()
        }
    }

    /// TextKit starts at the last fragment above the visible part, and all but the last cell of a row
    /// have no height. So this starts above the row that's at the top.
    override func viewportBounds(for controller: NSTextViewportLayoutController) -> CGRect {
        var bounds = super.viewportBounds(for: controller)
        guard let fragment = draftLayout.textLayoutFragment(for: bounds.origin) as? BlockFragment, fragment.info?.row != nil
        else { return bounds }
        let top = fragment.layoutFragmentFrame.minY - 1
        bounds.size.height += max(0, bounds.minY - top)
        bounds.origin.y = min(bounds.minY, top)
        return bounds
    }

    /// Gives blocks the look they'd have in a draft that was just opened.
    private func restyle(_ changed: Range<Int>) {
        guard !changed.isEmpty, changed.upperBound <= blocks.count, composition == nil else { return }
        storage.beginEditing()
        style(changed, from: start(ofBlock: changed.lowerBound), isSameShape: false, in: storage)
        storage.endEditing()
    }

    private func core<T>(_ body: () throws -> T) -> T? {
        let start = now()
        defer { times.bridge += now() - start }
        do {
            return try body()
        } catch {
            print("BRIDGE ERROR after \(lastCommand): \(error)")
            onProblem("\(error)")
            NSSound.beep()
            return nil
        }
    }

    private func ask(_ command: Command) -> Update? {
        lastCommand = "\(command)"
        return core { try draft.run(command: command) }.map(noted)
    }

    private func noted(_ update: Update) -> Update {
        lastOutcome = update.outcome
        if update.outcome != .done {
            onProblem("\(update.outcome)")
            NSSound.beep()
        }
        return update
    }

    /// Runs a command that no text view's own action goes with.
    func run(_ command: Command, showsCursor: Bool = true) {
        finishComposition()
        edit(.command(command)) {
            if let update = ask(command) {
                apply(update)
            }
        }
        if showsCursor {
            scrollRangeToVisible(selectedRange())
        }
    }

    /// Lets the text view do its own version of a command, and does the draft's if they differ or
    /// if the text view has nothing to do.
    private func run(_ command: Command, as action: () -> Void) {
        finishComposition()
        edit(.command(command)) {
            isAsked = false
            action()
            if !isAsked, let update = ask(command) {
                apply(update)
            }
        }
        scrollRangeToVisible(selectedRange())
    }

    private func edit(_ source: Source, _ change: () -> Void) {
        let before = self.source
        self.source = source
        editDepth += 1
        if case .typing = source {} else { holdText() }
        change()
        editDepth -= 1
        self.source = before
        settle()
    }

    private func settle() {
        guard editDepth == 0, composition == nil else { return }
        showSelection()
        keepLayout()
        if let anchor, anchor.offset <= storage.length, let top = top(at: anchor.offset), abs(top - anchor.top) > 0.5 {
            scroll(by: top - anchor.top)
        }
        anchor = nil
        check()
    }

    override func shouldChangeText(inRanges ranges: [NSValue], replacementStrings: [String]?) -> Bool {
        if isApplying || composition != nil {
            return super.shouldChangeText(inRanges: ranges, replacementStrings: replacementStrings)
        }
        // Without strings it's a change of attributes, such as from the Font menu.
        guard let strings = replacementStrings, strings.count == ranges.count else { return false }
        let changes = zip(ranges.map(\.rangeValue), strings).sorted { $0.0.location < $1.0.location }
        guard let (range, text) = changes.first else { return false }
        if changes.count > 1 {
            edit(.other) {
                for (range, text) in changes.reversed() {
                    if let update = replacement(range, text) {
                        apply(update)
                    }
                }
            }
            return false
        }
        let update: Update?
        switch source {
        case .command(let command):
            isAsked = true
            update = ask(command)
        case .correction:
            lastCommand = "correct \(range) \(text)"
            update = core { try draft.correct(range: range.bridged, text: text) }
            guard update?.outcome == .done else { return false }
        case .typing:
            if range != NSRange(selected) {
                select(range)
            }
            update = ask(text.isEmpty ? .delete : .type(text: text))
        case .other:
            holdText()
            update = replacement(range, text)
        }
        guard let update else { return false }
        if isSame(update.text, range, text, before: { self.storage.mutableString.substring(with: $0) }),
            super.shouldChangeText(inRanges: ranges, replacementStrings: replacementStrings)
        {
            allowed = (update, range.location, now())
            return true
        }
        refusals += 1
        apply(update)
        return false
    }

    /// Replaces words that the writer picked in Find or a menu. A correction changes nothing else,
    /// but can't go in code and addresses, or over symbols that are hidden. Typing can lose those, so
    /// it's only for text with one look.
    private func replacement(_ range: NSRange, _ text: String) -> Update? {
        lastCommand = "replace \(range) with \(text)"
        if let update = core({ try draft.correct(range: range.bridged, text: text) }), update.outcome == .done {
            return update
        }
        guard mode == .faded || pieces(of: range).count <= 1 else {
            refuse("can't replace text with different formats")
            return nil
        }
        select(range)
        return ask(text.isEmpty ? .delete : .type(text: text))
    }

    private func refuse(_ problem: String) {
        onProblem(problem)
        NSSound.beep()
    }

    /// The parts of a range that each have one format, link and block.
    private func pieces(of range: NSRange) -> [(range: NSRange, isProse: Bool)] {
        var found: [(NSRange, Bool)] = []
        var start = 0
        for block in blocks {
            let end = start + block.length
            defer { start = end + 1 }
            guard end >= range.location else { continue }
            guard start < range.end else { break }
            for run in block.runs {
                let whole = NSRange(location: start + run.range.location, length: run.range.length)
                let shared = NSIntersectionRange(whole, range)
                if shared.length > 0 {
                    found.append((shared, run.kind == .prose && run.formats == .plain && run.link == nil))
                }
            }
        }
        return found
    }

    /// AppKit changes the case of the whole selection in one edit, which would lose the formats in
    /// it. This does it part by part, and leaves out code and addresses.
    private func changeCase(_ change: (String) -> String, orElse wholeWord: () -> Void) {
        finishComposition()
        let selection = selectedRange()
        guard selection.length > 0 else {
            wholeWord()
            return
        }
        let text = storage.mutableString
        let changed = change(text.substring(with: selection)) as NSString
        edit(.other) {
            for (range, _) in pieces(of: selection).reversed() {
                let old = text.substring(with: range)
                let inSelection = NSRange(location: range.location - selection.location, length: range.length)
                let new = changed.length == selection.length ? changed.substring(with: inSelection) : change(old)
                guard new != old, core({ try draft.allowsCorrection(range: range.bridged) }) == true else { continue }
                lastCommand = "correct \(range) \(new)"
                if let update = core({ try draft.correct(range: range.bridged, text: new) }), update.outcome == .done {
                    apply(update)
                }
            }
        }
    }

    override func uppercaseWord(_ sender: Any?) {
        changeCase(\.localizedUppercase) { super.uppercaseWord(sender) }
    }

    override func lowercaseWord(_ sender: Any?) {
        changeCase(\.localizedLowercase) { super.lowercaseWord(sender) }
    }

    override func capitalizeWord(_ sender: Any?) {
        changeCase(\.localizedCapitalized) { super.capitalizeWord(sender) }
    }

    /// Only Services come through here. What they send back can't keep formats.
    override func readSelection(from pasteboard: NSPasteboard) -> Bool {
        let parts = pieces(of: selectedRange())
        guard parts.isEmpty || parts.count == 1 && parts[0].isProse else {
            refuse("can't replace text with different formats")
            return false
        }
        return paste(from: pasteboard)
    }

    override func validRequestor(
        forSendType sendType: NSPasteboard.PasteboardType?, returnType: NSPasteboard.PasteboardType?
    ) -> Any? {
        let parts = pieces(of: selectedRange())
        let isPlain = parts.isEmpty || parts.count == 1 && parts[0].isProse
        return returnType != nil && !isPlain ? nil : super.validRequestor(forSendType: sendType, returnType: returnType)
    }

    /// A table's cells need horizontal lines.
    override func menu(for event: NSEvent) -> NSMenu? {
        let menu = super.menu(for: event)
        let orientation = menu?.items.first { item in
            item.submenu?.items.contains { $0.action == #selector(changeLayoutOrientation(_:)) } ?? false
        }
        if let orientation {
            menu?.removeItem(orientation)
        }
        return menu
    }

    override func changeLayoutOrientation(_ sender: Any?) {}

    override func didChangeText() {
        if let (update, place, start) = allowed {
            allowed = nil
            times.storage += now() - start
            follow(update, changesText: false)
            if update.blocks.map({ $0.removed != $0.blocks.count }) ?? true {
                // The draft can say that another of some equal blocks is the new one.
                let changed = block(at: place)
                restyle(changed..<changed + 1)
            }
        }
        super.didChangeText()
        if !isApplying {
            settle()
        }
    }

    /// Whether two changes to the same text leave the same text.
    private func isSame(
        _ change: TextChange?, _ range: NSRange, _ text: String, before: (NSRange) -> String
    ) -> Bool {
        guard let change else {
            return NSString(string: before(range)).isEqual(to: text)
        }
        let changed = NSRange(change.range)
        let both = NSUnionRange(changed, range)
        func after(_ range: NSRange, _ text: String) -> NSString {
            let above = before(NSRange(location: both.location, length: range.location - both.location))
            let below = before(NSRange(location: range.end, length: both.end - range.end))
            return (above + text + below) as NSString
        }
        return after(changed, change.text).isEqual(to: after(range, text) as String)
    }

    /// AppKit also reports changes that aren't edits, and those don't make the pause longer.
    private func waitForPause() {
        pause?.invalidate()
        pause = Timer.scheduledTimer(withTimeInterval: 1, repeats: false) { [weak self] _ in
            _ = self?.core { try self?.draft.endRun() }
        }
    }

    private func apply(_ update: Update) {
        isApplying = true
        follow(update, changesText: true)
        didChangeText()
        isApplying = false
    }

    private func follow(_ update: Update, changesText: Bool) {
        let start = now()
        storage.beginEditing()
        if let change = update.text {
            waitForPause()
            if changesText {
                storage.replaceCharacters(in: NSRange(change.range), with: change.text)
            }
            let added = change.text.utf16.count - change.range.length
            draftLength += added
            if let held = anchor, NSRange(change.range).end <= held.offset {
                anchor?.offset += added
            }
        }
        if let change = update.blocks {
            let isSameShape = change.removed == change.blocks.count
            blocks.replaceSubrange(change.first..<change.first + change.removed, with: change.blocks)
            style(change.first..<change.first + change.blocks.count, from: change.start, isSameShape: isSameShape, in: storage)
        }
        storage.endEditing()
        times.storage += now() - start
        selected = update.selection
    }

    private func isTable(_ block: StyledBlock) -> Bool {
        block.containers.contains { $0.kind == .table }
    }

    private func isSameTable(_ index: Int, _ next: Int) -> Bool {
        guard blocks.indices.contains(index), blocks.indices.contains(next) else { return false }
        return isTable(blocks[index]) && blocks[next].containers.contains { $0.kind == .table && $0.continues }
    }

    private func isSameRow(_ index: Int, _ next: Int) -> Bool {
        guard isSameTable(index, next), case .tableCell(let row, _, _) = blocks[index].kind,
            case .tableCell(let nextRow, _, _) = blocks[next].kind
        else { return false }
        return row == nextRow
    }

    /// The cells of a row share their height, and a table's rows share its columns, so more blocks
    /// than the changed ones can need new looks. So can the ones beside them, because AppKit gives a
    /// paragraph the style of its first character when two of them join.
    private func style(_ changed: Range<Int>, from start: Int, isSameShape: Bool, in text: NSMutableAttributedString) {
        let isTogether = isSameShape && !changesColumns(changed, in: text) ? isSameRow : isSameTable
        var (first, end, start) = (changed.lowerBound, changed.upperBound, start)
        func goBack() {
            first -= 1
            start -= blocks[first].length + 1
        }
        while first > 0, isTogether(first - 1, first) { goBack() }
        while end > 0, isTogether(end - 1, end) { end += 1 }
        if first > 0 { goBack() }
        end = min(end + 1, blocks.count)
        while first > 0, isSameRow(first - 1, first) { goBack() }
        while end > 0, isSameRow(end - 1, end) { end += 1 }
        var columns: Int?
        var row: TableRow?
        for index in first..<end {
            let block = blocks[index]
            let info = BlockInfo()
            info.markers = look.markers(block)
            info.isSceneBreak = block.kind == .sceneBreak && mode == .hidden
            if case .tableCell(_, let column, _) = block.kind {
                if row == nil || !isSameRow(index - 1, index) {
                    if columns == nil || !isSameTable(index - 1, index) {
                        columns = self.columns(ofTableAt: index)
                    }
                    let new = TableRow(columns: columns ?? 1, lastColumn: lastColumn(ofRowAt: index), width: look.columnWidth)
                    let isChanged = index < changed.upperBound && index + new.lastColumn >= changed.lowerBound
                    let old = start < text.length ? (text.attribute(.block, at: start, effectiveRange: nil) as? BlockInfo)?.row : nil
                    row = !isChanged && old.map(new.isAlike) == true ? old : new
                }
                info.row = row
                info.column = column
            }
            let base = look.base(block, info: info)
            let range = NSRange(location: start, length: min(block.length + 1, text.length - start))
            if range.length > 0 {
                set(base, in: range, of: text, around: block.runs.filter(\.isStyled).map { run in
                    let range = NSRange(location: start + run.range.location, length: run.range.length)
                    return (range, look.attributes(run, in: block, base: base))
                })
            }
            if index == blocks.count - 1 {
                let isEmpty = block.length == 0
                draftLayout.infoAfterEnd = isEmpty ? info : nil
                attributesAfterEnd = isEmpty ? base : nil
            }
            start += block.length + 1
        }
        if end < blocks.count, blocks.last?.length != 0 {
            draftLayout.infoAfterEnd = nil
            attributesAfterEnd = nil
        }
    }

    /// Leaves out what looks right already. TextKit lays out a paragraph again after any change to
    /// its attributes, also if they stay the same.
    private func set(
        _ base: Attributes, in range: NSRange, of text: NSMutableAttributedString,
        around styled: [(range: NSRange, attributes: Attributes)]
    ) {
        func set(_ attributes: Attributes, in range: NSRange) {
            var differs = false
            text.enumerateAttributes(in: range) { old, _, stop in
                if !(old as NSDictionary).isEqual(to: attributes) {
                    differs = true
                    stop.pointee = true
                }
            }
            if differs { text.setAttributes(attributes, range: range) }
        }
        var place = range.location
        for (range, attributes) in styled {
            if range.location > place {
                set(base, in: NSRange(location: place, length: range.location - place))
            }
            set(attributes, in: range)
            place = range.end
        }
        if place < range.end {
            set(base, in: NSRange(location: place, length: range.end - place))
        }
    }

    private var attributesAfterEnd: Attributes?

    private func lastColumn(ofRowAt index: Int) -> Int {
        var last = index
        while isSameRow(last, last + 1) { last += 1 }
        return last - index
    }

    private func columns(ofTableAt index: Int) -> Int {
        var header = index
        while isSameTable(header - 1, header) { header -= 1 }
        return lastColumn(ofRowAt: header) + 1
    }

    /// Whether an edit in a table's header gave the table more or fewer columns than its rows have.
    private func changesColumns(_ changed: Range<Int>, in text: NSAttributedString) -> Bool {
        guard let index = changed.first(where: { if case .tableCell(0, _, _) = blocks[$0].kind { true } else { false } })
        else { return false }
        var below = index
        while isSameTable(below, below + 1) {
            below += 1
            guard case .tableCell(1..., _, _) = blocks[below].kind else { continue }
            let info = text.attribute(.block, at: start(ofBlock: below), effectiveRange: nil) as? BlockInfo
            return info?.row?.columns != columns(ofTableAt: index)
        }
        return false
    }

    private func load(_ page: Page) {
        let start = now()
        blocks = page.blocks
        let text = NSMutableAttributedString(string: page.text)
        if !blocks.isEmpty {
            style(0..<blocks.count, from: 0, isSameShape: false, in: text)
        }
        isApplying = true
        storage.setAttributedString(text)
        draftLength = text.length
        selected = page.selection
        didChangeText()
        isApplying = false
        times.storage += now() - start
        showSelection()
        keepLayout()
    }

    /// TextKit only guesses the height of text that it hasn't laid out, and the scroll bar jumps
    /// when it finds out.
    private func keepLayout() {
        guard keepsLayout else { return }
        let start = now()
        let document = draftLayout.documentRange
        draftLayout.ensureLayout(for: document)
        if let first = draftLayout.textLayoutFragment(for: document.location), first.layoutFragmentFrame.minY > 0 {
            // TextKit can leave a gap above the first paragraph when an input method has edited it.
            storage.beginEditing()
            storage.edited(.editedAttributes, range: NSRange(location: 0, length: storage.length), changeInLength: 0)
            storage.endEditing()
            draftLayout.ensureLayout(for: draftLayout.documentRange)
        }
        times.layout += now() - start
    }

    /// Typing takes the attributes of the character before the cursor, which can be in the block
    /// above.
    private func setTypingAttributes() {
        let place = selectedRange().location
        let text = storage.mutableString
        let isAtStart = place == 0 || text.character(at: place - 1) == 0x0A
        var attributes: Attributes
        if place == text.length, isAtStart {
            attributes = attributesAfterEnd ?? [:]
        } else {
            attributes = storage.attributes(at: isAtStart ? place : place - 1, effectiveRange: nil)
        }
        attributes[.attachment] = nil
        let isBlank = isAtStart && (place == text.length || text.character(at: place) == 0x0A)
        if isBlank, let paragraph = attributes[.paragraphStyle] as? NSParagraphStyle,
            paragraph.minimumLineHeight == Tokens.blankLineHeight,
            let taller = paragraph.mutableCopy() as? NSMutableParagraphStyle
        {
            taller.minimumLineHeight = (Tokens.textSize * Tokens.lineHeight).rounded()
            taller.maximumLineHeight = taller.minimumLineHeight
            attributes[.paragraphStyle] = taller
        }
        typingAttributes = attributes
    }

    private func check() {
        guard isChecked else { return }
        guard let page = try? draft.page() else { return }
        if !isTextKit2 {
            print("TEXTKIT 1 after \(lastCommand)")
        }
        let isSelectionSame = selectedRange() == NSRange(page.selection)
        guard !NSString(string: page.text).isEqual(to: storage.string) || !isSelectionSame else { return }
        resyncs += 1
        print(
            """
            RESYNC \(resyncs) after \(lastCommand) in \(mode)
              draft:  \(((try? draft.fileText()) ?? "").suffix(2000).debugDescription)
              bridge: \(page.text.suffix(2000).debugDescription) \(NSRange(page.selection))
              view:   \(storage.string.suffix(2000).debugDescription) \(selectedRange())
            """)
        load(page)
    }

    func switchMode() {
        finishComposition()
        let next = mode == .hidden ? ViewMode.faded : .hidden
        let held = rowToHold()
        guard var page = core({ try draft.setMode(mode: next) }) else { return }
        lastCommand = "switch to \(next)"
        mode = next
        look.mode = next
        // Symbols that were selected can be hidden now, and stay selected until something else is.
        if let selection = core({ try draft.select(selection: page.selection) }) {
            page.selection = selection
        }
        load(page)
        check()
        if let held, let place = place(of: held.row), let top = top(at: place) {
            scroll(by: top - held.top)
        }
    }

    private enum HeldRow {
        case cursor
        /// Counts the blocks that both modes have.
        case block(Int)
    }

    private func start(ofBlock index: Int) -> Int {
        blocks.prefix(index).reduce(0) { $0 + $1.length + 1 }
    }

    private func block(at offset: Int) -> Int {
        var start = 0
        for (index, block) in blocks.enumerated() {
            start += block.length + 1
            if offset < start { return index }
        }
        return max(blocks.count - 1, 0)
    }

    /// The top of the line at an offset, from the top of the visible part.
    func top(at offset: Int) -> CGFloat? {
        guard let (fragment, line) = line(at: offset) else { return nil }
        let origin = textContainerOrigin.y - visibleRect.minY
        return fragment.layoutFragmentFrame.minY + fragment.textLineFragments[line].typographicBounds.minY + origin
    }

    private func rowToHold() -> (row: HeldRow, top: CGFloat)? {
        if let top = top(at: selected.head), top > -Tokens.textSize, top < visibleRect.height {
            return (.cursor, top)
        }
        let isShared = { (block: StyledBlock) in block.kind != .tableRule }
        var start = 0
        var shared = 0
        for block in blocks {
            if isShared(block) {
                if let top = top(at: start), top >= 0 { return (.block(shared), top) }
                shared += 1
            }
            start += block.length + 1
        }
        return nil
    }

    private func place(of row: HeldRow) -> Int? {
        switch row {
        case .cursor: return selected.head
        case .block(let wanted):
            let shared = blocks.indices.filter { blocks[$0].kind != .tableRule }
            return shared.indices.contains(wanted) ? start(ofBlock: shared[wanted]) : nil
        }
    }

    /// Keeps the visible text still through an edit above it.
    private func holdText() {
        guard anchor == nil, composition == nil else { return }
        let y = visibleRect.minY - textContainerOrigin.y
        guard y > 0, let fragment = draftLayout.textLayoutFragment(for: CGPoint(x: 0, y: y)) else { return }
        let offset = offset(of: fragment.rangeInElement.location)
        anchor = top(at: offset).map { (offset, $0) }
    }

    private func scroll(by distance: CGFloat) {
        guard let clip = enclosingScrollView?.contentView else { return }
        let origin = NSPoint(x: clip.bounds.minX, y: clip.bounds.minY + distance)
        clip.scroll(to: clip.constrainBoundsRect(NSRect(origin: origin, size: clip.bounds.size)).origin)
        enclosingScrollView?.reflectScrolledClipView(clip)
    }

    private func offset(of location: any NSTextLocation) -> Int {
        draftLayout.offset(from: draftLayout.documentRange.location, to: location)
    }

    /// The line that a cursor at an offset is in. At a wrap, that's the lower one.
    private func line(at offset: Int) -> (fragment: BlockFragment, line: Int)? {
        let document = draftLayout.documentRange
        let isAfterEnd = offset == storage.length && offset > 0
        guard let location = draftLayout.location(document.location, offsetBy: isAfterEnd ? offset - 1 : offset),
            let fragment = draftLayout.textLayoutFragment(for: location) as? BlockFragment
        else { return nil }
        let into = offset - self.offset(of: fragment.rangeInElement.location)
        let lines = fragment.textLineFragments
        let line = lines.lastIndex { $0.characterRange.location <= into }
        return line.map { (fragment, $0) }
    }

    /// Every selection that the text view makes itself comes through here.
    override func setSelectedRanges(
        _ ranges: [NSValue], affinity: NSSelectionAffinity, stillSelecting: Bool
    ) {
        columnX = nil
        guard !isApplying, editDepth == 0, allowed == nil, composition == nil, let first = ranges.first?.rangeValue,
            let last = ranges.last?.rangeValue
        else {
            super.setSelectedRanges(ranges, affinity: affinity, stillSelecting: stillSelecting)
            setTypingAttributes()
            return
        }
        let before = NSRange(selected)
        let proposed = NSUnionRange(first, last)
        select(proposed)
        if !stillSelecting, NSRange(selected) == before, proposed != before, proposed.length > 0 {
            stepOut(from: before, to: proposed)
        }
        super.setSelectedRanges([NSValue(range: NSRange(selected))], affinity: affinity, stillSelecting: stillSelecting)
        setTypingAttributes()
    }

    private func select(_ range: NSRange) {
        let old = NSRange(selected)
        let isHeadFirst =
            range.length > 0
            && (range.end == old.end && range.location != old.location || range.end == selected.anchor && range.location != selected.anchor)
        let wanted = TextSelection(
            anchor: isHeadFirst ? range.end : range.location, head: isHeadFirst ? range.location : range.end)
        select(wanted)
    }

    private func select(_ wanted: TextSelection) {
        if let selection = core({ try draft.select(selection: wanted) }) {
            selected = selection
        }
    }

    /// In a table or code block that's selected whole, a step to another place inside it changes
    /// nothing. The head goes to its far side instead.
    private func stepOut(from before: NSRange, to proposed: NSRange) {
        let isStartMoving = proposed.end == before.end
        let head = isStartMoving ? proposed.location : proposed.end
        var first = block(at: head)
        var last = first
        while isSameTable(first - 1, first) { first -= 1 }
        while isSameTable(last, last + 1) { last += 1 }
        let isForward = isStartMoving ? proposed.location > before.location : proposed.end > before.end
        let edge = isForward ? start(ofBlock: last) + blocks[last].length : start(ofBlock: first)
        select(TextSelection(anchor: isStartMoving ? before.end : before.location, head: edge))
    }

    /// Puts the draft's selection on the screen.
    private func showSelection() {
        let range = NSRange(selected)
        isApplying = true
        if selectedRange() != range, range.end <= storage.length {
            setSelectedRange(range)
        } else {
            setTypingAttributes()
        }
        isApplying = false
    }

    override func selectAll(_ sender: Any?) {
        finishComposition()
        if let selection = core({ try draft.selectAll() }) {
            selected = selection
        }
        showSelection()
    }

    /// A click on a window behind others normally only brings it to the front.
    var takesFirstClick = false

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { takesFirstClick }

    override func mouseDown(with event: NSEvent) {
        _ = core { try draft.endRun() }
        super.mouseDown(with: event)
    }

    override func insertText(_ string: Any, replacementRange: NSRange) {
        if composition != nil {
            super.insertText(string, replacementRange: replacementRange)
            endComposition()
        } else if case .command = source {
            super.insertText(string, replacementRange: replacementRange)
        } else {
            edit(.typing) { super.insertText(string, replacementRange: replacementRange) }
        }
    }

    override func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
        if composition == nil {
            if replacementRange.location != NSNotFound, replacementRange != self.selectedRange() {
                setSelectedRange(replacementRange)
            }
            let range = self.selectedRange()
            composition = Composition(range: range, original: storage.attributedSubstring(from: range))
        }
        super.setMarkedText(string, selectedRange: selectedRange, replacementRange: replacementRange)
        if !hasMarkedText() {
            endComposition()
        }
    }

    override func unmarkText() {
        super.unmarkText()
        endComposition()
    }

    private func finishComposition() {
        guard composition != nil else { return }
        inputContext?.discardMarkedText()
        unmarkText()
    }

    /// Types what the input method left in the text into the draft. If it left nothing, the text
    /// that it was going to replace comes back.
    private func endComposition() {
        guard let composition, !hasMarkedText() else { return }
        self.composition = nil
        let (range, original) = (composition.range, composition.original)
        let placed = NSRange(location: range.location, length: storage.length - (draftLength - range.length))
        let putBack = {
            self.isApplying = true
            self.storage.replaceCharacters(in: placed, with: original)
            self.isApplying = false
        }
        edit(.other) {
            defer { restyle(block(at: range.location)..<block(at: max(NSRange(selected).end, range.end)) + 1) }
            guard placed.length > 0 else {
                putBack()
                return
            }
            let text = storage.mutableString.substring(with: placed)
            guard let update = ask(.type(text: text)) else { return }
            let whole = NSMutableString(string: storage.mutableString.substring(with: NSRange(location: 0, length: storage.length)))
            whole.replaceCharacters(in: placed, with: original.string)
            if isSame(update.text, range, text, before: { whole.substring(with: $0) }) {
                follow(update, changesText: false)
            } else {
                putBack()
                apply(update)
            }
        }
    }

    override func handleTextCheckingResults(
        _ results: [NSTextCheckingResult], forRange range: NSRange, types checkingTypes: NSTextCheckingTypes,
        options: [NSSpellChecker.OptionKey: Any] = [:], orthography: NSOrthography, wordCount: Int
    ) {
        guard composition == nil else { return }
        let allowed = results.filter { result in
            guard result.resultType != .orthography else { return true }
            guard result.range.end <= storage.length else { return false }
            return core { try draft.allowsCorrection(range: result.range.bridged) } ?? false
        }
        edit(.correction) {
            super.handleTextCheckingResults(
                allowed, forRange: range, types: checkingTypes, options: options, orthography: orthography,
                wordCount: wordCount)
        }
    }

    override func complete(_ sender: Any?) {}

    override func keyDown(with event: NSEvent) {
        let isReturn = event.keyCode == 36 || event.keyCode == 76
        if isReturn, event.modifierFlags.contains(.shift), !hasMarkedText() {
            run(.lineBreak)
        } else {
            super.keyDown(with: event)
        }
    }

    override func doCommand(by selector: Selector) {
        let asItself = { super.doCommand(by: selector) }
        switch selector {
        case #selector(insertNewline(_:)), #selector(insertNewlineIgnoringFieldEditor(_:)):
            run(.newLine, as: asItself)
        case #selector(insertLineBreak(_:)):
            run(.lineBreak)
        case #selector(insertTab(_:)), #selector(insertTabIgnoringFieldEditor(_:)):
            run(.indent)
        case #selector(insertBacktab(_:)):
            run(.outdent)
        case #selector(deleteBackward(_:)), #selector(deleteBackwardByDecomposingPreviousCharacter(_:)):
            run(.backspace, as: asItself)
        case #selector(deleteForward(_:)):
            run(.delete, as: asItself)
        case #selector(deleteWordBackward(_:)):
            run(.deleteWordBefore, as: asItself)
        case #selector(deleteWordForward(_:)):
            run(.deleteWordAfter, as: asItself)
        case #selector(deleteToBeginningOfLine(_:)), #selector(deleteToBeginningOfParagraph(_:)):
            delete(to: { super.moveToBeginningOfLine(nil) }, beside: .backspace)
        case #selector(deleteToEndOfLine(_:)), #selector(deleteToEndOfParagraph(_:)):
            delete(to: { super.moveToEndOfParagraph(nil) }, beside: .delete)
        default:
            asItself()
        }
    }

    private func delete(to move: () -> Void, beside: Command) {
        finishComposition()
        let before = selectedRange()
        guard before.length == 0 else {
            run(.deleteTo(offset: selected.head))
            return
        }
        isApplying = true
        move()
        let place = selectedRange().location
        setSelectedRange(before)
        isApplying = false
        run(place == before.location ? beside : .deleteTo(offset: place))
    }

    override func delete(_ sender: Any?) {
        run(.delete)
    }

    @objc func undo(_ sender: Any?) {
        run(.undo)
    }

    @objc func redo(_ sender: Any?) {
        run(.redo)
    }

    @objc func runItem(_ item: NSMenuItem) {
        if let command = item.representedObject as? Command {
            run(command)
        }
    }

    @objc func switchView(_ sender: Any?) {
        switchMode()
    }

    override func validateUserInterfaceItem(_ item: any NSValidatedUserInterfaceItem) -> Bool {
        switch item.action {
        case #selector(undo(_:)): (try? draft.canUndo()) ?? false
        case #selector(redo(_:)): (try? draft.canRedo()) ?? false
        case #selector(runItem(_:)), #selector(switchView(_:)): true
        default: super.validateUserInterfaceItem(item)
        }
    }

    override func moveUp(_ sender: Any?) {
        moveByLine(isDown: false, selects: false) { super.moveUp(sender) }
    }

    override func moveDown(_ sender: Any?) {
        moveByLine(isDown: true, selects: false) { super.moveDown(sender) }
    }

    override func moveUpAndModifySelection(_ sender: Any?) {
        moveByLine(isDown: false, selects: true) { super.moveUpAndModifySelection(sender) }
    }

    override func moveDownAndModifySelection(_ sender: Any?) {
        moveByLine(isDown: true, selects: true) { super.moveDownAndModifySelection(sender) }
    }

    /// The text view goes through a table cell by cell. This does the moves that start or end in
    /// one, and stays in the column.
    private func moveByLine(isDown: Bool, selects: Bool, outsideTables: () -> Void) {
        let range = NSRange(selected)
        let from = selects ? selected.head : isDown ? range.end : range.location
        guard composition == nil, let (fragment, index) = line(at: from) else {
            outsideTables()
            return
        }
        let start = offset(of: fragment.rangeInElement.location)
        let line = fragment.textLineFragments[index]
        let cursor = line.locationForCharacter(at: from - start).x + line.typographicBounds.minX
        let x = columnX ?? fragment.layoutFragmentFrame.minX + cursor
        if let head = placeInTable(beside: fragment, line: index, isDown: isDown, x: x) {
            let before = NSRange(selected)
            select(TextSelection(anchor: selects ? selected.anchor : head, head: head))
            if selects, NSRange(selected) == before {
                stepOut(from: before, to: isDown ? NSRange(location: before.location, length: before.length + 1) : NSRange(location: before.location, length: max(before.length - 1, 0)))
            }
            showSelection()
            scrollRangeToVisible(NSRange(location: head, length: 0))
            check()
        } else {
            outsideTables()
        }
        columnX = x
    }

    /// Where a move by a line goes, if that's from a table or to one.
    private func placeInTable(beside fragment: BlockFragment, line index: Int, isDown: Bool, x: CGFloat) -> Int? {
        var target = fragment
        var line = index + (isDown ? 1 : -1)
        if !fragment.textLineFragments.indices.contains(line) {
            guard let beside = fragmentBeside(fragment, isDown: isDown, x: x) else { return nil }
            target = beside
            line = isDown ? 0 : beside.textLineFragments.count - 1
        }
        let isInTable = fragment.info?.row != nil || target.info?.row != nil
        guard isInTable, target.textLineFragments.indices.contains(line) else { return nil }
        return offset(in: target, line: line, x: x)
    }

    private func fragmentBeside(_ fragment: BlockFragment, isDown: Bool, x: CGFloat) -> BlockFragment? {
        let row = fragment.info?.row
        let edge = isDown ? row?.cells[row?.lastColumn ?? 0]?.fragment : row?.cells[0]?.fragment
        let range = (edge ?? fragment).rangeInElement
        let beside = isDown ? range.endLocation : draftLayout.location(range.location, offsetBy: -1)
        guard let beside, let next = draftLayout.textLayoutFragment(for: beside) as? BlockFragment, next !== fragment
        else { return nil }
        guard let row = next.info?.row else { return next }
        return row.cells[min(Int(max(0, x) / row.columnWidth), row.lastColumn)]?.fragment
    }

    private func offset(in fragment: BlockFragment, line index: Int, x: CGFloat) -> Int {
        let line = fragment.textLineFragments[index]
        let point = CGPoint(x: x - fragment.layoutFragmentFrame.minX - line.typographicBounds.minX, y: line.typographicBounds.height / 2)
        let range = line.characterRange
        let isLastLine = index == fragment.textLineFragments.count - 1
        let end = isLastLine && line.attributedString.string.hasSuffix("\n") ? range.end - 1 : range.end
        var into = line.characterIndex(for: point)
        if line.fractionOfDistanceThroughGlyph(for: point) > 0.5 {
            into += 1
        }
        return offset(of: fragment.rangeInElement.location) + min(max(into, range.location), max(end, range.location))
    }

    /// The clipboard, dragging and Services get markdown.
    override func writeSelection(to pasteboard: NSPasteboard, types: [NSPasteboard.PasteboardType]) -> Bool {
        guard let markdown = core({ try draft.copyMarkdown() }) ?? nil else { return false }
        pasteboard.clearContents()
        return pasteboard.setString(markdown, forType: .string)
    }

    override var writablePasteboardTypes: [NSPasteboard.PasteboardType] { [.string] }
    override var readablePasteboardTypes: [NSPasteboard.PasteboardType] { [.string] }

    var pasteboard = NSPasteboard.general

    override func copy(_ sender: Any?) {
        finishComposition()
        _ = writeSelection(to: pasteboard, types: [.string])
    }

    override func cut(_ sender: Any?) {
        finishComposition()
        let markdown = core { try draft.copyMarkdown() } ?? nil
        run(.cut)
        if let markdown, selectedRange().length == 0 {
            pasteboard.clearContents()
            pasteboard.setString(markdown, forType: .string)
        }
    }

    override func paste(_ sender: Any?) {
        _ = paste(from: pasteboard)
    }

    override func pasteAsPlainText(_ sender: Any?) {
        paste(sender)
    }

    override func pasteAsRichText(_ sender: Any?) {
        paste(sender)
    }

    private func paste(from pasteboard: NSPasteboard) -> Bool {
        guard let text = pasteboard.string(forType: .string), !text.isEmpty else { return false }
        run(.paste(text: text))
        return true
    }

    override func readSelection(from pasteboard: NSPasteboard, type: NSPasteboard.PasteboardType) -> Bool {
        readSelection(from: pasteboard)
    }

    override var acceptableDragTypes: [NSPasteboard.PasteboardType] { [.string] }

    override func updateDragTypeRegistration() {
        registerForDraggedTypes(acceptableDragTypes)
    }

    override func performDragOperation(_ sender: any NSDraggingInfo) -> Bool {
        finishComposition()
        var place = characterIndexForInsertion(at: convert(sender.draggingLocation, from: nil))
        let isMove = sender.draggingSource as? DraftView === self && sender.draggingSourceOperationMask.contains(.move)
        if isMove {
            let moved = selectedRange()
            guard place < moved.location || place > moved.end else { return false }
            let length = draftLength
            run(.cut)
            guard lastOutcome == .done else { return false }
            if place > moved.end {
                place += draftLength - length
            }
        }
        setSelectedRange(NSRange(location: min(max(place, 0), storage.length), length: 0))
        return paste(from: sender.draggingPasteboard)
    }
}

extension StyledRun {
    var isStyled: Bool { kind != .prose || link != nil || formats != .plain }
}

extension Formats {
    static let plain = Formats(bold: false, italic: false, strikethrough: false, code: false)
}
