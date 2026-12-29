import AppKit

/// Draws what's around a block's text, and puts the cells of a table's row beside each other.
final class BlockFragment: NSTextLayoutFragment {
    /// How many blocks were drawn since the start, so that a test can tell whether a key drew.
    static var drawCount = 0

    let info: BlockInfo?
    weak var layout: DraftLayout?

    init(textElement: NSTextElement, info: BlockInfo?, layout: DraftLayout) {
        self.info = info
        self.layout = layout
        super.init(textElement: textElement, range: textElement.elementRange)
        if let info, let row = info.row {
            row.cells[info.column] = TableRow.Cell(fragment: self)
        }
    }

    required init?(coder: NSCoder) {
        nil
    }

    private var columnWidth: CGFloat { layout?.textContainer?.size.width ?? Tokens.columnWidth }
    private var isLastCell: Bool { info?.row.map { info?.column == $0.lastColumn } ?? false }
    private var ownHeight: CGFloat { super.layoutFragmentFrame.height }

    /// Every cell of a row but the last has no height, so the next cell starts at the same top. The
    /// last cell is as high as the row.
    override var layoutFragmentFrame: CGRect {
        var frame = super.layoutFragmentFrame
        guard let row = info?.row else { return frame }
        let heights = row.cells.values.compactMap { $0.fragment?.ownHeight }
        frame.size.height = isLastCell ? heights.max() ?? frame.height : 0
        return frame
    }

    override var renderingSurfaceBounds: CGRect {
        let left = -super.layoutFragmentFrame.minX - Tokens.indent
        let around = CGRect(x: left, y: 0, width: columnWidth + Tokens.indent * 2, height: ownHeight + 2)
        return super.renderingSurfaceBounds.union(around)
    }

    override func draw(at point: CGPoint, in context: CGContext) {
        Self.drawCount += 1
        super.draw(at: point, in: context)
        let left = point.x - super.layoutFragmentFrame.minX
        if let info, let line = textLineFragments.first {
            draw(info, beside: line, left: left, top: point.y, in: context)
        }
        if let info = layout?.infoAfterEnd, let line = textLineFragments.last, textLineFragments.count > 1,
            line.characterRange.length == 0, layout?.documentRange.endLocation.isEqual(rangeInElement.endLocation) == true
        {
            draw(info, beside: line, left: left, top: point.y, in: context)
        }
    }

    private func draw(_ info: BlockInfo, beside line: NSTextLineFragment, left: CGFloat, top: CGFloat, in context: CGContext) {
        let bounds = line.typographicBounds
        for (text, level) in info.markers {
            let font = NSFont(name: "SourceSerif4SmText-Regular", size: Tokens.textSize) ?? .systemFont(ofSize: Tokens.textSize)
            let string = NSAttributedString(string: text, attributes: [.font: font, .foregroundColor: Tokens.secondary])
            let marker = CTLineCreateWithAttributedString(string)
            let width = CTLineGetTypographicBounds(marker, nil, nil, nil)
            let x = left + CGFloat(level) * Tokens.indent - Tokens.markerGap - width
            context.saveGState()
            context.translateBy(x: x, y: top + bounds.minY + line.glyphOrigin.y)
            context.scaleBy(x: 1, y: -1)
            context.textMatrix = .identity
            context.textPosition = .zero
            CTLineDraw(marker, context)
            context.restoreGState()
        }
        context.setFillColor(Tokens.line.cgColor)
        if info.isSceneBreak {
            context.fill(CGRect(x: left, y: (top + bounds.midY).rounded(), width: columnWidth, height: 1))
        }
        if isLastCell, info === self.info {
            context.fill(CGRect(x: left, y: (top + layoutFragmentFrame.height).rounded() - 1, width: columnWidth, height: 1))
        }
    }
}

/// TextKit takes fragments to be below each other, so finding the text at a point needs help in a
/// row of cells.
final class DraftLayout: NSTextLayoutManager, NSTextLayoutManagerDelegate {
    /// An empty block at the end of the text has no characters, so its paragraph has no attributes.
    var infoAfterEnd: BlockInfo?

    func textLayoutManager(
        _ textLayoutManager: NSTextLayoutManager, textLayoutFragmentFor location: any NSTextLocation,
        in textElement: NSTextElement
    ) -> NSTextLayoutFragment {
        let text = (textElement as? NSTextParagraph)?.attributedString
        let hasText = (text?.length ?? 0) > 0
        let info = hasText ? text?.attribute(.block, at: 0, effectiveRange: nil) as? BlockInfo : nil
        return BlockFragment(textElement: textElement, info: info, layout: self)
    }

    override func textLayoutFragment(for position: CGPoint) -> NSTextLayoutFragment? {
        let found = super.textLayoutFragment(for: position)
        guard let row = (found as? BlockFragment)?.info?.row else { return found }
        let column = Int(max(0, position.x) / row.columnWidth)
        return row.cells[min(column, row.lastColumn)]?.fragment ?? found
    }

    override func lineFragmentRange(
        for point: CGPoint, inContainerAt location: any NSTextLocation
    ) -> NSTextRange? {
        guard let cell = textLayoutFragment(for: point) as? BlockFragment, cell.info?.row != nil else {
            return super.lineFragmentRange(for: point, inContainerAt: location)
        }
        let y = point.y - cell.layoutFragmentFrame.minY
        let lines = cell.textLineFragments
        guard let line = lines.first(where: { $0.typographicBounds.maxY > y }) ?? lines.last,
            let start = self.location(cell.rangeInElement.location, offsetBy: line.characterRange.location)
        else { return nil }
        return NSTextRange(location: start, end: self.location(start, offsetBy: line.characterRange.length))
    }
}
