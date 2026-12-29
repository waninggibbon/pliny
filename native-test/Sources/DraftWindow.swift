import AppKit

final class DraftWindow {
    let window: NSWindow
    let scrollView: NSScrollView
    let view: DraftView

    init(name: String, text: String, folder: URL?, mode: ViewMode) throws {
        view = try DraftView(fileText: text, mode: mode, folder: folder)
        let frame = NSRect(x: 0, y: 0, width: 760, height: 900)
        window = NSWindow(
            contentRect: frame, styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered,
            defer: false)
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: .aqua)
        window.title = "\(name) (never saved)"
        scrollView = NSScrollView(frame: frame)
        scrollView.hasVerticalScroller = true
        view.setFrameSize(scrollView.contentSize)
        scrollView.documentView = view
        window.contentView = scrollView
        window.initialFirstResponder = view
        view.onProblem = { [weak window] in window?.subtitle = $0 }
        window.center()
    }

    convenience init(file: URL, mode: ViewMode) throws {
        let text = try String(contentsOf: file, encoding: .utf8)
        try self.init(name: file.lastPathComponent, text: text, folder: file.deletingLastPathComponent(), mode: mode)
    }
}

func mainMenu() -> NSMenu {
    let main = NSMenu()
    func menu(_ title: String, _ items: [NSMenuItem]) {
        let menu = NSMenu(title: title)
        menu.items = items
        let item = NSMenuItem(title: title, action: nil, keyEquivalent: "")
        item.submenu = menu
        main.addItem(item)
    }
    func item(_ title: String, _ action: Selector, _ key: String = "", _ modifiers: NSEvent.ModifierFlags = .command)
        -> NSMenuItem
    {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: key)
        item.keyEquivalentModifierMask = modifiers
        return item
    }
    func command(_ title: String, _ command: Command, _ key: String, _ modifiers: NSEvent.ModifierFlags = .command)
        -> NSMenuItem
    {
        let item = item(title, #selector(DraftView.runItem(_:)), key, modifiers)
        item.representedObject = command
        return item
    }
    func find(_ title: String, _ action: NSTextFinder.Action, _ key: String, _ modifiers: NSEvent.ModifierFlags = .command)
        -> NSMenuItem
    {
        let item = item(title, #selector(NSTextView.performTextFinderAction(_:)), key, modifiers)
        item.tag = action.rawValue
        return item
    }
    menu("Pliny Native Test", [item("Quit", #selector(NSApplication.terminate(_:)), "q")])
    menu(
        "Edit",
        [
            item("Undo", #selector(DraftView.undo(_:)), "z"),
            item("Redo", #selector(DraftView.redo(_:)), "z", [.command, .shift]),
            .separator(),
            item("Cut", #selector(NSText.cut(_:)), "x"),
            item("Copy", #selector(NSText.copy(_:)), "c"),
            item("Paste", #selector(NSText.paste(_:)), "v"),
            item("Select All", #selector(NSText.selectAll(_:)), "a"),
            .separator(),
            find("Find…", .showFindInterface, "f"),
            find("Find and Replace…", .showReplaceInterface, "f", [.command, .option]),
            find("Find Next", .nextMatch, "g"),
            find("Find Previous", .previousMatch, "g", [.command, .shift]),
            .separator(),
            item("Check Spelling While Typing", #selector(NSTextView.toggleContinuousSpellChecking(_:))),
            item("Correct Spelling Automatically", #selector(NSTextView.toggleAutomaticSpellingCorrection(_:))),
            item("Smart Quotes", #selector(NSTextView.toggleAutomaticQuoteSubstitution(_:))),
            item("Smart Dashes", #selector(NSTextView.toggleAutomaticDashSubstitution(_:))),
            item("Text Replacement", #selector(NSTextView.toggleAutomaticTextReplacement(_:))),
        ])
    let headings = (1...6).map { level in
        command("Heading \(level)", .heading(level: UInt8(level)), "\(level)", [.command, .option])
    }
    menu(
        "Format",
        [
            command("Bold", .format(format: .bold), "b"),
            command("Italic", .format(format: .italic), "i"),
            command("Strikethrough", .format(format: .strikethrough), "x", [.command, .shift]),
            command("Code", .format(format: .code), "e"),
            .separator(),
            command("Text", .paragraph, "0", [.command, .option]),
        ] + headings + [
            command("Numbered List", .numberedList, "7", [.command, .shift]),
            command("Bulleted List", .bulletedList, "8", [.command, .shift]),
            command("Quote", .quote, "9", [.command, .shift]),
        ])
    menu("View", [item("Switch Between Hidden and Faded", #selector(DraftView.switchView(_:)), "/")])
    return main
}
