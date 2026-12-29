import AppKit

/// The values that the GPUI window uses, from `pliny-theme`, so both draw the same text.
enum Tokens {
    static let page = NSColor.white
    static let text = NSColor(gray: 0x1a)
    static let secondary = NSColor(gray: 0x52)
    static let faded = NSColor(gray: 0x64)
    static let line = NSColor(gray: 0xd1)
    static let link = NSColor(srgbRed: 0.08, green: 0.36, blue: 0.56, alpha: 1)

    static let textSize: CGFloat = 19
    static let codeSize: CGFloat = 16
    static let referenceSize: CGFloat = 12.5
    static let lineHeight: CGFloat = 1.62
    static let blankLineHeight: CGFloat = 18
    static let columnWidth: CGFloat = 558
    static let sideMargin: CGFloat = 52
    static let pageMargin: CGFloat = 44
    static let indent: CGFloat = 28
    static let markerGap: CGFloat = 8
    static let cellPadding: CGFloat = 10

    struct Heading {
        let size, lineHeight, above, below: CGFloat
    }

    static func heading(_ level: UInt8) -> Heading {
        switch level {
        case 1: Heading(size: 1.72, lineHeight: 1.22, above: 1.2, below: 0.4)
        case 2: Heading(size: 1.24, lineHeight: 1.35, above: 1.2, below: 0)
        case 3: Heading(size: 1.05, lineHeight: 1.62, above: 0.5, below: 0)
        default: Heading(size: 1, lineHeight: 1.62, above: 0.5, below: 0)
        }
    }
}

extension NSColor {
    convenience init(gray: Int) {
        self.init(srgbRed: CGFloat(gray) / 255, green: CGFloat(gray) / 255, blue: CGFloat(gray) / 255, alpha: 1)
    }
}

extension NSAttributedString.Key {
    static let block = NSAttributedString.Key("pliny.block")
}

/// What a layout fragment needs to know about its block.
final class BlockInfo: NSObject {
    /// Each marker, and the level of the text after it.
    var markers: [(text: String, level: Int)] = []
    var isSceneBreak = false
    var column = 0
    /// Nothing outside a table's cells.
    var row: TableRow?

    override func isEqual(_ object: Any?) -> Bool {
        guard let other = object as? BlockInfo else { return false }
        return markers.elementsEqual(other.markers, by: ==) && isSceneBreak == other.isSceneBreak
            && column == other.column && row === other.row
    }

    override var hash: Int { markers.count }
}

/// The cells of one row, which share the row's height.
final class TableRow {
    struct Cell {
        weak var fragment: BlockFragment?
    }

    /// How many the table has. A row can have fewer.
    let columns: Int
    let lastColumn: Int
    let width: CGFloat
    var cells: [Int: Cell] = [:]

    init(columns: Int, lastColumn: Int, width: CGFloat) {
        self.columns = columns
        self.lastColumn = lastColumn
        self.width = width
    }

    var columnWidth: CGFloat { width / CGFloat(max(columns, 1)) }

    func isAlike(_ other: TableRow) -> Bool {
        columns == other.columns && lastColumn == other.lastColumn && width == other.width
    }
}

typealias Attributes = [NSAttributedString.Key: Any]

final class Look {
    var mode = ViewMode.hidden
    var folder: URL?
    var columnWidth = Tokens.columnWidth
    private var fonts: [String: NSFont] = [:]
    private var pictures: [String: NSTextAttachment] = [:]

    /// The attributes of the whole block and of the line feed after it.
    func base(_ block: StyledBlock, info: BlockInfo) -> Attributes {
        let paragraph = NSMutableParagraphStyle()
        paragraph.lineBreakStrategy = []
        var size = Tokens.textSize
        var height = (Tokens.textSize * Tokens.lineHeight).rounded()
        var isBold = false
        switch block.kind {
        case .heading(let level):
            let heading = Tokens.heading(level)
            size *= heading.size
            height = (size * heading.lineHeight).rounded()
            paragraph.paragraphSpacingBefore = (Tokens.textSize * heading.above).rounded()
            paragraph.paragraphSpacing = (Tokens.textSize * heading.below).rounded()
            isBold = true
        case .code, .properties, .source:
            size = Tokens.codeSize
            height = (size * Tokens.lineHeight).rounded()
        case .blank where block.length == 0:
            height = Tokens.blankLineHeight
        default:
            break
        }
        paragraph.minimumLineHeight = height
        paragraph.maximumLineHeight = hasPicture(block) ? 0 : height
        let levels = mode == .hidden ? block.containers.count { $0.kind != .table } : 0
        var indent = CGFloat(levels) * Tokens.indent
        if let row = info.row, case .tableCell(_, let column, let alignment) = block.kind {
            indent = CGFloat(column) * row.columnWidth
            paragraph.tailIndent = indent + row.columnWidth - Tokens.cellPadding
            paragraph.alignment = switch alignment {
            case .center: .center
            case .right: .right
            default: .left
            }
        }
        paragraph.headIndent = indent
        paragraph.firstLineHeadIndent = indent
        return [
            .font: font(size: size, isCode: isCode(block), isBold: isBold, isItalic: isQuoted(block)),
            .foregroundColor: isQuoted(block) ? Tokens.secondary : Tokens.text,
            .paragraphStyle: paragraph,
            .block: info,
        ]
    }

    func attributes(_ run: StyledRun, in block: StyledBlock, base: Attributes) -> Attributes {
        var attributes = base
        let size = (base[.font] as? NSFont)?.pointSize ?? Tokens.textSize
        let isHeading = if case .heading = block.kind { true } else { false }
        let isSymbol = run.kind == .symbol
        attributes[.font] = font(
            size: run.formats.code ? Tokens.codeSize * size / Tokens.textSize : size,
            isCode: run.formats.code || isCode(block),
            isBold: run.formats.bold || isHeading,
            isItalic: run.formats.italic != (isQuoted(block) && !isSymbol && !run.formats.code))
        if run.formats.strikethrough {
            attributes[.strikethroughStyle] = NSUnderlineStyle.single.rawValue
        }
        if run.link != nil {
            attributes[.foregroundColor] = Tokens.link
        }
        switch run.kind {
        case .symbol:
            attributes[.foregroundColor] = Tokens.faded
        case .image(let address, _) where mode == .hidden:
            attributes[.attachment] = picture(address)
        case .footnoteReference where mode == .hidden:
            attributes[.font] = font(size: Tokens.referenceSize, isCode: false, isBold: true, isItalic: false)
            attributes[.baselineOffset] = Tokens.textSize * 0.35
            attributes[.foregroundColor] = Tokens.secondary
        default:
            break
        }
        return attributes
    }

    func markers(_ block: StyledBlock) -> [(text: String, level: Int)] {
        guard mode == .hidden else { return [] }
        var level = 0
        var found: [(String, Int)] = []
        for container in block.containers {
            let text: String? = switch container.kind {
            case .table, .quote: nil
            case .item(_, .some(true)): "☑"
            case .item(_, .some(false)): "☐"
            case .item(.some(let number), _): "\(number)."
            case .item: "•"
            case .footnote(let label): "\(label)."
            }
            level += container.kind == .table ? 0 : 1
            if let text, !container.continues {
                found.append((text, level))
            }
        }
        return found
    }

    private func isCode(_ block: StyledBlock) -> Bool {
        switch block.kind {
        case .code, .properties, .source: true
        default: false
        }
    }

    private func isQuoted(_ block: StyledBlock) -> Bool {
        !isCode(block) && block.containers.contains { $0.kind == .quote }
    }

    private func hasPicture(_ block: StyledBlock) -> Bool {
        mode == .hidden && block.runs.contains { if case .image = $0.kind { true } else { false } }
    }

    private func font(size: CGFloat, isCode: Bool, isBold: Bool, isItalic: Bool) -> NSFont {
        let key = "\(size) \(isCode) \(isBold) \(isItalic)"
        if let font = fonts[key] { return font }
        let family = isCode ? "Menlo" : "Source Serif 4 SmText"
        var traits: NSFontTraitMask = []
        if isBold { traits.insert(.boldFontMask) }
        if isItalic { traits.insert(.italicFontMask) }
        let named = NSFontManager.shared.font(withFamily: family, traits: traits, weight: isBold ? 9 : 5, size: size)
        let font = named ?? .systemFont(ofSize: size, weight: isBold ? .bold : .regular)
        fonts[key] = font
        return font
    }

    private func picture(_ address: String) -> NSTextAttachment {
        let key = "\(address) \(columnWidth)"
        if let picture = pictures[key] { return picture }
        let file = folder.map { $0.appendingPathComponent(address) }
        let image = file.flatMap { NSImage(contentsOf: $0) }
            ?? NSImage(systemSymbolName: "photo", accessibilityDescription: address)
        let picture = NSTextAttachment()
        picture.image = image
        if let size = image?.size, size.width > 0 {
            let scale = min(1, columnWidth / size.width)
            picture.bounds = CGRect(x: 0, y: 0, width: size.width * scale, height: size.height * scale)
        }
        pictures[key] = picture
        return picture
    }
}
