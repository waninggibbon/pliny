use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    mem,
    panic::{self, AssertUnwindSafe},
    rc::{Rc, Weak},
};

use html5ever::{
    Attribute, ParseOpts, QualName,
    interface::{ElementFlags, NodeOrText, QuirksMode, TreeSink},
    local_name, ns, parse_document,
    tendril::{StrTendril, TendrilSink as _},
};

use pulldown_cmark::{Event, Parser, Tag};

use crate::{
    Format, Formats,
    markdown::{self, is_punctuation},
};

/// Elements deeper than this are read as plain text, so that a page can't use up the stack.
const DEEPEST_ELEMENT: usize = 200;

/// Lists and quotes nest no deeper than this. Each level indents every line inside it, so deeper
/// nesting would let a small paste make a huge text.
const DEEPEST_NESTING: usize = 8;

/// A table has no more columns than this, for the same reason.
const MOST_COLUMNS: usize = 64;

/// HTML nested deeper than this, or longer, is pasted as its plain text. html5ever takes time in
/// proportion to the depth for each element, so deeper HTML can keep it busy for minutes. The
/// depth is the one of the tree that html5ever builds, as [`adds_depth`] counts it.
const DEEPEST_HTML: usize = 256;
const LONGEST_HTML: usize = 16 << 20;

/// How much HTML html5ever gets at once, in bytes.
const CHUNK: usize = 1 << 10;

/// A footnote's note is looked for in no more elements than this, so that links to a large part of
/// a page can't make the search slow.
const LARGEST_NOTE: usize = 2_000;

/// Parsing HTML takes no more work than this for each byte of it, or this in all if that's more.
/// html5ever copies formatting elements into every paragraph that they're left open over, so a
/// few bytes could otherwise make millions of nodes.
const MOST_WORK_PER_BYTE: usize = 50;
const FEWEST_MOST_WORK: usize = 1 << 20;

/// The work of a node and an attribute of the tree, about the bytes that each takes besides the
/// text in it.
const NODE_WORK: usize = 64;
const ATTRIBUTE_WORK: usize = 32;

/// What a paste of formatted text puts in the draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FromHtml {
    /// Markdown for `edit.paste`.
    pub text: String,
    /// The pictures that are left out because they aren't on the web, such as ones that came with
    /// the copy itself.
    pub pictures_left_out: usize,
    /// Why the text is the plain text and has none of the formatting, if the HTML couldn't
    /// become markdown.
    pub fallback: Option<Fallback>,
}

/// Why HTML from another app didn't become markdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallback {
    /// It's longer than 16 MB.
    TooLong,
    /// Its elements nest more than 256 deep.
    TooDeep,
    /// Its tree would take far more room than the HTML does.
    TooMuchWork,
    /// html5ever panicked.
    Unreadable,
}

/// Formatted text from another app as markdown, with labels for its footnotes still to choose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PastedHtml {
    text: String,
    has_notes: bool,
    pictures_left_out: usize,
    fallback: Option<Fallback>,
}

/// The markdown for a paste of the HTML that another app put on the clipboard with some plain
/// text. It's the plain text where the HTML shows source as a code editor does, with its lines
/// kept as they are or in a monospace font and no formatting, or where the HTML has nothing in
/// it. This takes time in proportion to the HTML.
pub fn read_pasted_html(html: &str, plain_text: &str) -> PastedHtml {
    let plain = |pictures_left_out, fallback| PastedHtml {
        text: plain_text.into(),
        has_notes: false,
        pictures_left_out,
        fallback,
    };
    let converted = match convert(html, &Rc::default()) {
        Ok(converted) => converted,
        Err(fallback) => return plain(0, Some(fallback)),
    };
    let has_plain_text = !plain_text.trim().is_empty();
    let is_source = !converted.has_formatting && has_plain_text && converted.is_source;
    if converted.text.is_empty() || is_source {
        return plain(converted.pictures_left_out, None);
    }
    PastedHtml {
        text: converted.text,
        has_notes: converted.has_notes,
        pictures_left_out: converted.pictures_left_out,
        fallback: None,
    }
}

impl PastedHtml {
    /// A paste of plain text, which is markdown already.
    pub fn plain(text: String) -> Self {
        Self {
            text,
            has_notes: false,
            pictures_left_out: 0,
            fallback: None,
        }
    }

    /// Whether [`Self::labeled`] needs the text of the section.
    pub fn has_notes(&self) -> bool {
        self.has_notes
    }

    /// The paste for a section with this text. Its footnotes get labels that the section doesn't
    /// have, as `insert.footnote` does.
    pub fn labeled(self, section_text: &str) -> FromHtml {
        let text = if self.has_notes {
            relabeled(&self.text, section_text)
        } else {
            self.text
        };
        FromHtml {
            text,
            pictures_left_out: self.pictures_left_out,
            fallback: self.fallback,
        }
    }
}

/// [`read_pasted_html`] and [`PastedHtml::labeled`] at once.
pub fn paste_from_html(html: &str, plain_text: &str, section_text: &str) -> FromHtml {
    read_pasted_html(html, plain_text).labeled(section_text)
}

/// Markdown with its footnotes numbered from 1, skipping the labels that a section has.
fn relabeled(markdown: &str, section_text: &str) -> String {
    let taken = labels_in(section_text);
    let mut next_number = 0_u64;
    let mut new_labels: HashMap<String, String> = HashMap::new();
    let mut text = String::with_capacity(markdown.len());
    let mut copied = 0;
    for (event, range) in Parser::new_ext(markdown, markdown::options()).into_offset_iter() {
        let (Event::FootnoteReference(label) | Event::Start(Tag::FootnoteDefinition(label))) =
            event
        else {
            continue;
        };
        let start = range.start + "[^".len();
        let end = start + label.len();
        if markdown.get(range.start..start) != Some("[^")
            || markdown.get(start..end) != Some(&label)
        {
            continue;
        }
        let new_label = new_labels.entry(label.to_string()).or_insert_with(|| {
            loop {
                next_number += 1;
                let number = next_number.to_string();
                if !taken.contains(number.as_str()) {
                    break number;
                }
            }
        });
        text.push_str(markdown.get(copied..start).unwrap_or_default());
        text.push_str(new_label);
        copied = end;
    }
    text.push_str(markdown.get(copied..).unwrap_or_default());
    text
}

/// What follows each `[^` in a text, up to the next `]`.
fn labels_in(text: &str) -> HashSet<&str> {
    text.match_indices("[^")
        .filter_map(|(start, opening)| {
            let after = text.get(start + opening.len()..)?;
            after.split_once(']').map(|(label, _)| label)
        })
        .collect()
}

struct Converted {
    text: String,
    pictures_left_out: usize,
    has_formatting: bool,
    has_notes: bool,
    /// Whether the HTML shows source text, as a code editor's does.
    is_source: bool,
}

/// `work` counts the nodes, bytes of attributes and steps that the conversion takes.
fn convert(html: &str, work: &Rc<Cell<usize>>) -> Result<Converted, Fallback> {
    if html.len() > LONGEST_HTML {
        return Err(Fallback::TooLong);
    }
    let most_work = most_work(html);
    let is_too_deep = Rc::new(Cell::new(false));
    let document = without_panic(|| {
        let sink = Sink::new(work.clone(), most_work, is_too_deep.clone());
        let mut parser = parse_document(sink, ParseOpts::default());
        let stopped = || {
            if is_too_deep.get() {
                Err(Fallback::TooDeep)
            } else if work.get() > most_work {
                Err(Fallback::TooMuchWork)
            } else {
                Ok(())
            }
        };
        // html5ever can't be stopped inside a chunk, and looks through every open element for
        // each tag, so a chunk is short enough that the tags in one can't open many more.
        for chunk in chunks(html, CHUNK) {
            parser.process(StrTendril::from_slice(chunk));
            stopped()?;
        }
        let document = parser.finish();
        stopped()?;
        Ok(document)
    })?;
    let mut converter = Converter::new(&document, work);
    let mut blocks = Blocks::default();
    converter.walk_children(&document, &Context::default(), &mut blocks);
    let edges = mem::take(&mut blocks.edges);
    let blocks = blocks.finish();
    let mut notes = Vec::new();
    let mut next = 0;
    while let Some((label, note)) = converter.queued.get(next).cloned() {
        next += 1;
        let mut content = Blocks::default();
        converter.walk_children(&note, &Context::default(), &mut content);
        notes.push((label, content.finish()));
    }
    let has_formatting = !notes.is_empty() || blocks.iter().any(Block::has_formatting);
    let mut text = write_blocks(&blocks);
    if edges.starts_with_space && matches!(blocks.first(), Some(Block::Paragraph(_))) {
        text = format!(" {text}");
    }
    if edges.ends_with_space
        && notes.is_empty()
        && matches!(blocks.last(), Some(Block::Paragraph(_)))
    {
        text.push(' ');
    }
    let mut parts: Vec<String> = vec![text];
    parts.extend(notes.iter().map(|(label, blocks)| {
        let note = write_blocks(blocks);
        let note = indent(&note, &format!("[^{label}]: "), "    ");
        note.trim_end().to_string()
    }));
    parts.retain(|part| !part.is_empty());
    Ok(Converted {
        text: parts.join("\n\n"),
        pictures_left_out: converter.pictures_left_out,
        has_formatting,
        has_notes: !notes.is_empty(),
        is_source: converter.is_source,
    })
}

/// html5ever is a parser from outside, so a page that makes it panic mustn't end the app.
fn without_panic<T>(read: impl FnOnce() -> Result<T, Fallback>) -> Result<T, Fallback> {
    panic::catch_unwind(AssertUnwindSafe(read)).unwrap_or(Err(Fallback::Unreadable))
}

fn most_work(html: &str) -> usize {
    MOST_WORK_PER_BYTE
        .saturating_mul(html.len())
        .max(FEWEST_MOST_WORK)
}

/// Pieces of a text about as long as `length`, each ending at the end of a character.
fn chunks(text: &str, length: usize) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let ends = length.min(rest.len())..=rest.len();
        let (chunk, after) = ends
            .into_iter()
            .find_map(|end| rest.split_at_checked(end))?;
        rest = after;
        Some(chunk)
    })
}

/// An element, a text or the document, as html5ever builds it.
struct Node {
    parent: RefCell<Option<Weak<Node>>>,
    children: RefCell<Vec<Rc<Node>>>,
    /// How many of the elements around it and itself add to the depth. A template's content has
    /// the depth of its template.
    depth: Cell<usize>,
    data: NodeData,
}

enum NodeData {
    Document,
    Element {
        name: QualName,
        attributes: RefCell<Vec<Attribute>>,
        template: Option<Rc<Node>>,
    },
    Text(RefCell<StrTendril>),
    Other,
}

impl Node {
    fn new(data: NodeData) -> Rc<Self> {
        Rc::new(Self {
            parent: RefCell::new(None),
            children: RefCell::new(Vec::new()),
            depth: Cell::new(0),
            data,
        })
    }

    fn parent(&self) -> Option<Rc<Node>> {
        self.parent.borrow().as_ref().and_then(Weak::upgrade)
    }

    /// The element's name in lowercase, or `None` for anything else or an element that isn't
    /// HTML, such as SVG.
    fn name(&self) -> Option<&str> {
        match &self.data {
            NodeData::Element { name, .. } if name.ns == ns!(html) => Some(&name.local),
            _ => None,
        }
    }

    fn is_element(&self) -> bool {
        matches!(self.data, NodeData::Element { .. })
    }

    fn attribute(&self, wanted: &str) -> Option<String> {
        let NodeData::Element { attributes, .. } = &self.data else {
            return None;
        };
        let attributes = attributes.borrow();
        let attribute = attributes
            .iter()
            .find(|attribute| attribute.name.ns == ns!() && &*attribute.name.local == wanted)?;
        Some(attribute.value.to_string())
    }

    fn children(&self) -> Vec<Rc<Node>> {
        self.children.borrow().clone()
    }

    /// The text in it, with a line feed for each `<br>`, and without what's left out of a paste.
    fn text(&self) -> String {
        let mut text = String::new();
        let mut stack: Vec<Rc<Node>> = self.children().into_iter().rev().collect();
        while let Some(child) = stack.pop() {
            match &child.data {
                NodeData::Text(content) => text.push_str(&content.borrow()),
                NodeData::Element { .. } if child.name() == Some("br") => text.push('\n'),
                NodeData::Element { .. } if !child.name().is_some_and(is_skipped) => {
                    stack.extend(child.children().into_iter().rev());
                }
                _ => {}
            }
        }
        text
    }

    fn style_sheet(&self) -> String {
        let children = self.children.borrow();
        let texts = children.iter().filter_map(|child| match &child.data {
            NodeData::Text(text) => Some(text.borrow().to_string()),
            _ => None,
        });
        texts.collect()
    }
}

impl Node {
    /// Takes out the nodes that this one holds, which are its children and a template's content.
    fn take_held(&mut self, held: &mut Vec<Rc<Node>>) {
        held.append(self.children.get_mut());
        if let NodeData::Element { template, .. } = &mut self.data {
            held.extend(template.take());
        }
    }
}

impl Drop for Node {
    // Dropping a deep tree one node inside another would use up the stack.
    fn drop(&mut self) {
        let mut stack = Vec::new();
        self.take_held(&mut stack);
        while let Some(node) = stack.pop() {
            if let Ok(mut node) = Rc::try_unwrap(node) {
                node.take_held(&mut stack);
            }
        }
    }
}

/// Whether an element under `parent` adds to the depth that [`DEEPEST_HTML`] limits. The ones that
/// a browser closes by itself don't, so a list in a list is one deeper and not two. That goes only
/// for an item in its list, a part of a table in its table and a paragraph outside a paragraph,
/// because html5ever nests them in each other without end elsewhere, such as `<dd>` in `<li>`.
fn adds_depth(node: &Node, parent: &Node) -> bool {
    if !node.is_element() {
        return false;
    }
    let Some(name) = node.name() else {
        return true;
    };
    let is_in = |parents: &[&str]| parent.name().is_some_and(|name| parents.contains(&name));
    match name {
        "html" | "body" => false,
        "li" => !is_in(&["ul", "ol", "menu", "dir"]),
        "dt" | "dd" => !is_in(&["dl"]),
        "thead" | "tbody" | "tfoot" | "colgroup" => !is_in(&["table"]),
        "tr" => !is_in(&["table", "thead", "tbody", "tfoot"]),
        "td" | "th" => !is_in(&["tr"]),
        "p" => is_in(&["p"]),
        _ => !VOID.contains(&name),
    }
}

/// Elements that hold nothing.
const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

fn is_same(one: &Rc<Node>, other: &Rc<Node>) -> bool {
    Rc::ptr_eq(one, other)
}

fn key(node: &Rc<Node>) -> *const Node {
    Rc::as_ptr(node)
}

fn add_work(work: &Cell<usize>, amount: usize) {
    work.set(work.get().saturating_add(amount));
}

/// Builds the tree until it takes more than `most_work` or is deeper than [`DEEPEST_HTML`], and
/// then lets html5ever finish the chunk it's reading without keeping what it makes.
struct Sink {
    document: Rc<Node>,
    nameless: QualName,
    work: Rc<Cell<usize>>,
    most_work: usize,
    is_too_deep: Rc<Cell<bool>>,
}

impl Sink {
    fn new(work: Rc<Cell<usize>>, most_work: usize, is_too_deep: Rc<Cell<bool>>) -> Self {
        Self {
            document: Node::new(NodeData::Document),
            nameless: QualName::new(None, ns!(), local_name!("")),
            work,
            most_work,
            is_too_deep,
        }
    }

    fn is_full(&self) -> bool {
        self.work.get() > self.most_work || self.is_too_deep.get()
    }

    fn append_child(&self, parent: &Rc<Node>, child: Rc<Node>) {
        Self::detach(&child);
        *child.parent.borrow_mut() = Some(Rc::downgrade(parent));
        parent.children.borrow_mut().push(child.clone());
        self.set_depth(child, parent.clone());
    }

    /// Sets the depth of a node that's now under `parent`, and of everything in it. html5ever
    /// moves elements with what's in them when tags are closed in the wrong order.
    fn set_depth(&self, node: Rc<Node>, parent: Rc<Node>) {
        let mut stack = vec![(node, parent)];
        while let Some((node, parent)) = stack.pop() {
            let depth = parent.depth.get() + usize::from(adds_depth(&node, &parent));
            // What's in it has the right depth already, because that was set when it went in.
            if depth == node.depth.get() {
                continue;
            }
            node.depth.set(depth);
            if depth > DEEPEST_HTML {
                self.is_too_deep.set(true);
                return;
            }
            if let NodeData::Element {
                template: Some(content),
                ..
            } = &node.data
            {
                content.depth.set(depth);
                let children = content.children.borrow();
                add_work(&self.work, children.len());
                stack.extend(
                    children
                        .iter()
                        .map(|child| (child.clone(), content.clone())),
                );
            }
            let children = node.children.borrow();
            add_work(&self.work, children.len());
            stack.extend(children.iter().map(|child| (child.clone(), node.clone())));
        }
    }

    fn detach(node: &Rc<Node>) {
        if let Some(parent) = node.parent() {
            parent
                .children
                .borrow_mut()
                .retain(|child| !is_same(child, node));
        }
        *node.parent.borrow_mut() = None;
    }
}

impl TreeSink for Sink {
    type Handle = Rc<Node>;
    type Output = Rc<Node>;
    type ElemName<'a> = &'a QualName;

    fn finish(self) -> Rc<Node> {
        self.document.clone()
    }

    fn parse_error(&self, _: Cow<'static, str>) {}

    fn get_document(&self) -> Rc<Node> {
        self.document.clone()
    }

    fn elem_name<'a>(&'a self, target: &'a Rc<Node>) -> &'a QualName {
        match &target.data {
            NodeData::Element { name, .. } => name,
            _ => &self.nameless,
        }
    }

    fn create_element(
        &self,
        name: QualName,
        attributes: Vec<Attribute>,
        flags: ElementFlags,
    ) -> Rc<Node> {
        let attributes = if self.is_full() {
            Vec::new()
        } else {
            let attribute_work: usize = attributes
                .iter()
                .map(|attribute| {
                    ATTRIBUTE_WORK + attribute.name.local.len() + attribute.value.len()
                })
                .sum();
            add_work(&self.work, NODE_WORK + attribute_work);
            attributes
        };
        Node::new(NodeData::Element {
            name,
            attributes: RefCell::new(attributes),
            template: flags.template.then(|| Node::new(NodeData::Document)),
        })
    }

    fn create_comment(&self, _: StrTendril) -> Rc<Node> {
        Node::new(NodeData::Other)
    }

    fn create_pi(&self, _: StrTendril, _: StrTendril) -> Rc<Node> {
        Node::new(NodeData::Other)
    }

    fn append(&self, parent: &Rc<Node>, child: NodeOrText<Rc<Node>>) {
        if self.is_full() {
            return;
        }
        match child {
            NodeOrText::AppendNode(node) => self.append_child(parent, node),
            NodeOrText::AppendText(text) => {
                if let Some(last) = parent.children.borrow().last()
                    && let NodeData::Text(content) = &last.data
                {
                    content.borrow_mut().push_tendril(&text);
                    return;
                }
                add_work(&self.work, NODE_WORK);
                self.append_child(parent, Node::new(NodeData::Text(RefCell::new(text))));
            }
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &Rc<Node>,
        previous_element: &Rc<Node>,
        child: NodeOrText<Rc<Node>>,
    ) {
        if element.parent().is_some() {
            self.append_before_sibling(element, child);
        } else {
            self.append(previous_element, child);
        }
    }

    fn append_doctype_to_document(&self, _: StrTendril, _: StrTendril, _: StrTendril) {}

    fn get_template_contents(&self, target: &Rc<Node>) -> Rc<Node> {
        match &target.data {
            NodeData::Element {
                template: Some(contents),
                ..
            } => contents.clone(),
            _ => Node::new(NodeData::Document),
        }
    }

    fn same_node(&self, one: &Rc<Node>, other: &Rc<Node>) -> bool {
        is_same(one, other)
    }

    fn set_quirks_mode(&self, _: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &Rc<Node>, new_node: NodeOrText<Rc<Node>>) {
        if self.is_full() {
            return;
        }
        let Some(parent) = sibling.parent() else {
            return;
        };
        let node = match new_node {
            NodeOrText::AppendText(text) => {
                let children = parent.children.borrow();
                let index = children.iter().rposition(|child| is_same(child, sibling));
                add_work(&self.work, children.len() - index.unwrap_or(0));
                let before = index
                    .and_then(|index| index.checked_sub(1))
                    .and_then(|index| children.get(index));
                if let Some(before) = before
                    && let NodeData::Text(content) = &before.data
                {
                    content.borrow_mut().push_tendril(&text);
                    return;
                }
                Node::new(NodeData::Text(RefCell::new(text)))
            }
            NodeOrText::AppendNode(node) => node,
        };
        Self::detach(&node);
        let mut children = parent.children.borrow_mut();
        // Searched from the end, because the sibling is most often a table and html5ever moves
        // what follows it to its front.
        let Some(index) = children.iter().rposition(|child| is_same(child, sibling)) else {
            return;
        };
        add_work(&self.work, children.len() - index);
        *node.parent.borrow_mut() = Some(Rc::downgrade(&parent));
        children.insert(index, node.clone());
        drop(children);
        self.set_depth(node, parent);
    }

    fn add_attrs_if_missing(&self, target: &Rc<Node>, added: Vec<Attribute>) {
        let NodeData::Element { attributes, .. } = &target.data else {
            return;
        };
        let mut attributes = attributes.borrow_mut();
        for attribute in added {
            if !attributes.iter().any(|old| old.name == attribute.name) {
                attributes.push(attribute);
            }
        }
    }

    fn remove_from_parent(&self, target: &Rc<Node>) {
        Self::detach(target);
    }

    fn reparent_children(&self, node: &Rc<Node>, new_parent: &Rc<Node>) {
        let children = mem::take(&mut *node.children.borrow_mut());
        for child in &children {
            *child.parent.borrow_mut() = Some(Rc::downgrade(new_parent));
        }
        new_parent
            .children
            .borrow_mut()
            .extend(children.iter().cloned());
        for child in children {
            self.set_depth(child, new_parent.clone());
        }
    }
}

/// Elements whose content isn't part of what's written.
fn is_skipped(name: &str) -> bool {
    matches!(
        name,
        "head"
            | "title"
            | "script"
            | "style"
            | "template"
            | "noscript"
            | "meta"
            | "link"
            | "iframe"
            | "object"
            | "embed"
            | "canvas"
            | "video"
            | "audio"
            | "source"
            | "track"
            | "map"
            | "button"
            | "select"
            | "textarea"
            | "datalist"
            | "dialog"
    ) || name.contains(':') && name != "o:p"
}

fn is_block(name: &str) -> bool {
    matches!(
        name,
        "address"
            | "article"
            | "aside"
            | "body"
            | "caption"
            | "center"
            | "dd"
            | "details"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "header"
            | "hgroup"
            | "html"
            | "legend"
            | "li"
            | "main"
            | "nav"
            | "p"
            | "section"
            | "summary"
    )
}

/// What an element's styles say, as far as markdown can hold it.
#[derive(Clone, Debug, Default)]
struct Declared {
    bold: Option<bool>,
    italic: Option<bool>,
    is_struck: bool,
    is_hidden: bool,
    is_preformatted: bool,
    is_monospace: bool,
    /// The element is the number or bullet of an item in Word.
    is_list_marker: bool,
    /// The paragraph is an item in Word, in this list and at this level.
    word_list: Option<(String, usize)>,
    is_comment: bool,
}

/// The properties that [`Declared::read_one`] reads.
const KNOWN_PROPERTIES: [&str; 14] = [
    "font-weight",
    "font-style",
    "font",
    "font-family",
    "text-decoration",
    "text-decoration-line",
    "display",
    "visibility",
    "mso-hide",
    "white-space",
    "mso-list",
    "mso-special-character",
    "mso-element",
    "mso-comment-reference",
];

/// The declarations in a style of the properties that matter here, each property once with its
/// last value, in lowercase.
fn declarations(style: &str) -> Vec<(String, String)> {
    let mut known: Vec<(String, String)> = Vec::new();
    for declaration in style.split(';') {
        let Some((property, value)) = declaration.split_once(':') else {
            continue;
        };
        let property = property.trim().to_ascii_lowercase();
        if !KNOWN_PROPERTIES.contains(&property.as_str()) {
            continue;
        }
        let value = value.trim().trim_end_matches("!important").trim();
        set_declaration(&mut known, property, value.to_ascii_lowercase());
    }
    known
}

fn set_declaration(declarations: &mut Vec<(String, String)>, property: String, value: String) {
    declarations.retain(|(old, _)| *old != property);
    declarations.push((property, value));
}

impl Declared {
    fn read(&mut self, declarations: &[(String, String)]) {
        for (property, value) in declarations {
            self.read_one(property, value);
        }
    }

    fn read_one(&mut self, property: &str, value: &str) {
        match property {
            "font-weight" => self.bold = weight(value),
            "font-style" => match value {
                "italic" | "oblique" => self.italic = Some(true),
                "normal" => self.italic = Some(false),
                _ => {}
            },
            // The shorthand also sets the weight and style back to normal, but writers of HTML
            // for the clipboard put it on spans with bold and italic elements around them.
            "font" => {
                let mut words = value.split_whitespace();
                for word in words.by_ref() {
                    if is_font_size(word) {
                        break;
                    }
                    if weight(word) == Some(true) {
                        self.bold = Some(true);
                    } else if matches!(word, "italic" | "oblique") {
                        self.italic = Some(true);
                    }
                }
                self.is_monospace |= is_monospace(&words.collect::<Vec<_>>().join(" "));
            }
            "font-family" => self.is_monospace = is_monospace(value),
            "text-decoration" | "text-decoration-line" if value.contains("line-through") => {
                self.is_struck = true;
            }
            "display" if value == "none" => self.is_hidden = true,
            "visibility" if value == "hidden" => self.is_hidden = true,
            "mso-hide" if value == "all" => self.is_hidden = true,
            "white-space" => self.is_preformatted = value == "pre",
            "mso-list" => match value {
                "ignore" => self.is_list_marker = true,
                "none" | "skip" => self.word_list = None,
                _ => self.word_list = word_list(value),
            },
            "mso-special-character" if value == "comment" => self.is_comment = true,
            "mso-element" if value.starts_with("comment") => self.is_comment = true,
            "mso-comment-reference" => self.is_comment = true,
            _ => {}
        }
    }
}

fn weight(value: &str) -> Option<bool> {
    match value {
        "bold" | "bolder" => Some(true),
        "normal" | "lighter" => Some(false),
        _ => value.parse::<u16>().ok().map(|weight| weight >= 600),
    }
}

/// Whether a word of the `font` shorthand is its size, which comes just before the family.
fn is_font_size(word: &str) -> bool {
    let starts_with_number = word
        .chars()
        .next()
        .is_some_and(|character| character.is_ascii_digit() || character == '.');
    let is_weight = word.parse::<u16>().is_ok();
    let is_keyword = matches!(
        word.split('/').next().unwrap_or_default(),
        "xx-small"
            | "x-small"
            | "small"
            | "medium"
            | "large"
            | "x-large"
            | "xx-large"
            | "xxx-large"
            | "larger"
            | "smaller"
    );
    (starts_with_number && !is_weight) || is_keyword
}

/// Whether a list of font families, in lowercase, puts a monospace font first.
fn is_monospace(families: &str) -> bool {
    const MONOSPACE: [&str; 14] = [
        "monospace",
        "menlo",
        "monaco",
        "consolas",
        "courier",
        "sf mono",
        "fira code",
        "fira mono",
        "jetbrains mono",
        "source code pro",
        "cascadia",
        "dejavu sans mono",
        "roboto mono",
        "ubuntu mono",
    ];
    let first = families.split(',').next().unwrap_or_default();
    let first = first
        .trim()
        .trim_matches(|character| character == '"' || character == '\'');
    MONOSPACE.iter().any(|font| first.starts_with(font))
}

/// Word's list and level of an item, from a value such as `l0 level2 lfo1`.
fn word_list(value: &str) -> Option<(String, usize)> {
    let mut list = String::new();
    let mut level = None;
    for word in value.split_whitespace() {
        if let Some(number) = word.strip_prefix("level") {
            level = number.parse::<usize>().ok();
        } else {
            list.push_str(word);
            list.push(' ');
        }
    }
    Some((list, level?.max(1)))
}

/// The styles that a `<style>` element gives to classes. Others don't matter here.
#[derive(Default)]
struct StyleRules {
    by_class: HashMap<String, Vec<(String, String)>>,
}

impl StyleRules {
    fn read(&mut self, sheet: &str) {
        let sheet = without_comments(sheet);
        let mut rest = sheet.as_str();
        while let Some(open) = rest.find('{') {
            let selectors = rest.get(..open).unwrap_or("").trim();
            let after = rest.get(open + 1..).unwrap_or("");
            if selectors.starts_with('@') {
                rest = after_block(after);
                continue;
            }
            let Some(close) = after.find('}') else {
                break;
            };
            let declarations = declarations(after.get(..close).unwrap_or(""));
            for selector in selectors.split(',') {
                let class = selector.trim().split_once('.').map(|(_, class)| class);
                let is_simple = class.is_some_and(|class| {
                    !class.is_empty()
                        && class.chars().all(|character| {
                            character.is_alphanumeric() || "-_".contains(character)
                        })
                });
                if let Some(class) = class.filter(|_| is_simple) {
                    let rules = self.by_class.entry(class.into()).or_default();
                    for (property, value) in &declarations {
                        set_declaration(rules, property.clone(), value.clone());
                    }
                }
            }
            rest = after.get(close + 1..).unwrap_or("");
        }
    }
}

fn without_comments(sheet: &str) -> String {
    let mut text = String::with_capacity(sheet.len());
    let mut rest = sheet;
    while let Some(start) = rest.find("/*") {
        text.push_str(rest.get(..start).unwrap_or(""));
        rest = rest
            .get(start + 2..)
            .and_then(|rest| rest.find("*/").and_then(|end| rest.get(end + 2..)))
            .unwrap_or("");
    }
    text.push_str(rest);
    text.replace("<!--", "").replace("-->", "")
}

/// What follows the block that a rule such as `@media` opens, with blocks inside it.
fn after_block(text: &str) -> &str {
    let mut depth = 1_usize;
    for (index, character) in text.char_indices() {
        match character {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return text.get(index + 1..).unwrap_or("");
                }
            }
            _ => {}
        }
    }
    ""
}

/// Which links are footnote references, and which elements are their notes.
#[derive(Default)]
struct Footnotes {
    notes: HashMap<*const Node, Rc<Node>>,
    is_note: HashSet<*const Node>,
    back_links: HashSet<*const Node>,
}

impl Footnotes {
    /// A link is a reference if it leads to an element further on that links back to it, as
    /// notes from Word, Google Docs, Wikipedia and most blogs do.
    fn find(document: &Rc<Node>, work: &Cell<usize>) -> Self {
        let mut ids: HashMap<String, Rc<Node>> = HashMap::new();
        let mut links: Vec<(Rc<Node>, String)> = Vec::new();
        let mut order: HashMap<*const Node, usize> = HashMap::new();
        let mut stack = vec![document.clone()];
        while let Some(node) = stack.pop() {
            add_work(work, 1);
            order.insert(key(&node), order.len());
            if !node.is_element() {
                stack.extend(node.children().into_iter().rev());
                continue;
            }
            for attribute in ["id", "name"] {
                if let Some(id) = node.attribute(attribute).filter(|id| !id.is_empty()) {
                    ids.entry(id).or_insert_with(|| node.clone());
                }
            }
            if node.name() == Some("a")
                && let Some(target) = node.attribute("href").and_then(|href| fragment(&href))
            {
                links.push((node.clone(), target));
            }
            stack.extend(node.children().into_iter().rev());
        }
        let mut footnotes = Self::default();
        let mut links_in: HashMap<*const Node, Vec<(Rc<Node>, String)>> = HashMap::new();
        for (link, target) in &links {
            let Some(target) = ids.get(target) else {
                continue;
            };
            let names = names_around(link);
            if names.is_empty() || !looks_like_reference(link) {
                continue;
            }
            let note = note_around(target);
            let is_further_on = order.get(&key(link)) < order.get(&key(&note));
            if !is_further_on || is_inside(link, &note) {
                continue;
            }
            let inside = links_in
                .entry(key(&note))
                .or_insert_with(|| links_inside(&note, work));
            let back_links: Vec<_> = inside
                .iter()
                .filter(|(_, target)| names.contains(target))
                .map(|(back_link, _)| key(back_link))
                .collect();
            if back_links.is_empty() {
                continue;
            }
            footnotes.back_links.extend(back_links);
            footnotes.is_note.insert(key(&note));
            footnotes.notes.insert(key(link), note);
        }
        footnotes
    }
}

/// Whether a link reads as a footnote's marker, such as `1`, `[a]` or `†`, or is raised as one.
fn looks_like_reference(link: &Rc<Node>) -> bool {
    let is_raised = |node: &Rc<Node>| node.name() == Some("sup");
    if link.parent().is_some_and(|parent| is_raised(&parent))
        || link.children().iter().any(is_raised)
    {
        return true;
    }
    let text = link.text();
    let marker = text
        .trim()
        .trim_start_matches(['[', '('])
        .trim_end_matches([']', ')']);
    (1..=4).contains(&marker.chars().count())
        && marker
            .chars()
            .all(|character| character.is_alphanumeric() || "*†‡".contains(character))
}

/// The target of a link within the same page, such as `note` for `#note`.
fn fragment(href: &str) -> Option<String> {
    let target = href.trim().strip_prefix('#')?;
    (!target.is_empty()).then(|| target.to_string())
}

/// The ids and names of a link and the two elements around it, which a note can link back to.
fn names_around(link: &Rc<Node>) -> Vec<String> {
    let mut names = Vec::new();
    let mut node = Some(link.clone());
    for _ in 0..3 {
        let Some(current) = node else {
            break;
        };
        names.extend(current.attribute("id"));
        names.extend(current.attribute("name"));
        node = current.parent();
    }
    names.retain(|name| !name.is_empty());
    names
}

/// The element that holds a note, from the element that a reference leads to.
fn note_around(target: &Rc<Node>) -> Rc<Node> {
    let mut nearest_block = None;
    let mut node = Some(target.clone());
    for _ in 0..8 {
        let Some(current) = node else {
            break;
        };
        let style = current
            .attribute("style")
            .unwrap_or_default()
            .replace(' ', "");
        let is_word_note =
            style.contains("mso-element:footnote") && !style.contains("footnote-list");
        if current.name() == Some("li") || is_word_note {
            return current;
        }
        if nearest_block.is_none() && current.name().is_some_and(is_block) {
            nearest_block = Some(current.clone());
        }
        node = current.parent();
    }
    nearest_block.unwrap_or_else(|| target.clone())
}

fn is_inside(node: &Rc<Node>, ancestor: &Rc<Node>) -> bool {
    let mut current = Some(node.clone());
    for _ in 0..DEEPEST_ELEMENT {
        let Some(node) = current else {
            return false;
        };
        if is_same(&node, ancestor) {
            return true;
        }
        current = node.parent();
    }
    false
}

/// The links within the page in an element, unless it's too large to be a note or has a heading.
fn links_inside(note: &Rc<Node>, work: &Cell<usize>) -> Vec<(Rc<Node>, String)> {
    let mut links = Vec::new();
    let mut stack = vec![note.clone()];
    let mut count = 0;
    while let Some(node) = stack.pop() {
        add_work(work, 1);
        count += 1;
        let is_heading = matches!(node.name(), Some("h1" | "h2" | "h3" | "h4" | "h5" | "h6"));
        if count > LARGEST_NOTE || is_heading {
            return Vec::new();
        }
        if node.name() == Some("a")
            && let Some(target) = node.attribute("href").and_then(|href| fragment(&href))
        {
            links.push((node.clone(), target));
        }
        stack.extend(node.children());
    }
    links
}

/// The formatting and link that an element gives the text in it.
#[derive(Clone, Default)]
struct Context {
    formats: Formats,
    link: Option<Rc<str>>,
    is_in_block: bool,
    is_in_heading: bool,
    depth: usize,
    nesting: usize,
}

impl Context {
    fn deeper(&self) -> Self {
        Self {
            depth: self.depth + 1,
            ..self.clone()
        }
    }

    fn nested(&self) -> Self {
        Self {
            nesting: self.nesting + 1,
            ..self.clone()
        }
    }

    fn set(&mut self, format: Format, is_on: bool) {
        self.formats = if is_on {
            self.formats.with(format)
        } else {
            self.formats.without(format)
        };
    }
}

#[derive(Clone, Debug)]
enum Content {
    Text(String),
    Break,
    Picture { alt: String, source: String },
    Reference(String),
    Checkbox(bool),
}

#[derive(Clone, Debug)]
struct Piece {
    content: Content,
    formats: Formats,
    link: Option<Rc<str>>,
}

impl Piece {
    fn is_space(&self) -> bool {
        matches!(&self.content, Content::Text(text) if text.chars().all(|character| character == ' '))
    }
}

#[derive(Debug)]
enum Block {
    Paragraph(Vec<Piece>),
    Heading(usize, Vec<Piece>),
    Code { info: String, text: String },
    Rule,
    Quote(Vec<Block>),
    List(List),
    Table(Vec<Vec<Vec<Piece>>>),
    WordItem(WordItem),
}

impl Block {
    fn has_formatting(&self) -> bool {
        match self {
            Self::Paragraph(pieces) => pieces.iter().any(|piece| {
                piece.formats != Formats::default()
                    || piece.link.is_some()
                    || !matches!(piece.content, Content::Text(_) | Content::Break)
            }),
            _ => true,
        }
    }
}

#[derive(Debug)]
struct List {
    is_numbered: bool,
    start: u64,
    items: Vec<Item>,
}

#[derive(Debug, Default)]
struct Item {
    task: Option<bool>,
    blocks: Vec<Block>,
}

#[derive(Debug)]
struct WordItem {
    list: String,
    level: usize,
    is_numbered: bool,
    start: u64,
    blocks: Vec<Block>,
}

/// The blocks of an element, and the text of the paragraph that isn't finished yet.
#[derive(Default)]
struct Blocks {
    blocks: Vec<Block>,
    pieces: Vec<Piece>,
    edges: Edges,
}

/// Whether text outside any block has spaces before and after it, as a copy of part of a
/// paragraph does. Spaces inside a block don't show in a browser, so they don't count.
#[derive(Default)]
struct Edges {
    has_content: bool,
    is_last_content_loose: bool,
    has_space_before: bool,
    starts_with_space: bool,
    ends_with_space: bool,
}

impl Edges {
    fn add(&mut self, content: &Content, is_loose: bool) {
        let text = match content {
            Content::Text(text) => Some(text.as_str()),
            Content::Break => return,
            _ => None,
        };
        if text.is_some_and(|text| text.trim().is_empty()) {
            self.has_space_before |= is_loose;
            self.ends_with_space |= is_loose && self.is_last_content_loose;
            return;
        }
        if !self.has_content {
            let has_space = self.has_space_before || text.is_some_and(|text| text.starts_with(' '));
            self.starts_with_space = is_loose && has_space;
            self.has_content = true;
        }
        self.is_last_content_loose = is_loose;
        self.ends_with_space = is_loose && text.is_some_and(|text| text.ends_with(' '));
    }

    fn add_block(&mut self) {
        self.has_content = true;
        self.is_last_content_loose = false;
        self.ends_with_space = false;
    }
}

impl Blocks {
    fn push(&mut self, content: Content, context: &Context) {
        self.edges.add(&content, !context.is_in_block);
        let formats = if context.is_in_heading {
            context.formats.without(Format::Bold)
        } else {
            context.formats
        };
        let formats = match content {
            Content::Text(_) => formats,
            _ => formats.without(Format::Code),
        };
        self.pieces.push(Piece {
            content,
            formats,
            link: context.link.clone(),
        });
    }

    fn text(&mut self, text: &str, context: &Context) {
        let text: String = text
            .chars()
            .filter_map(|character| match character {
                ' ' | '\t' | '\n' | '\r' | '\u{c}' | '\u{a0}' => Some(' '),
                _ if character.is_control() => None,
                _ => Some(character),
            })
            .collect();
        if !text.is_empty() {
            self.push(Content::Text(text), context);
        }
    }

    fn flush(&mut self) {
        let pieces = mem::take(&mut self.pieces);
        self.blocks
            .extend(paragraphs(pieces).into_iter().map(Block::Paragraph));
    }

    fn block(&mut self, block: Block) {
        self.flush();
        self.edges.add_block();
        self.blocks.push(block);
    }

    fn extend(&mut self, blocks: Vec<Block>) {
        if !blocks.is_empty() {
            self.edges.add_block();
        }
        self.blocks.extend(blocks);
    }

    fn finish(mut self) -> Vec<Block> {
        self.flush();
        group_word_items(self.blocks)
    }
}

/// The paragraphs in some pieces, with spaces as a browser shows them, and two or more line breaks
/// in a row as the end of a paragraph.
fn paragraphs(pieces: Vec<Piece>) -> Vec<Vec<Piece>> {
    let mut paragraphs = Vec::new();
    let mut paragraph: Vec<Piece> = Vec::new();
    let mut breaks = 0;
    let mut is_after_space = true;
    for mut piece in pieces {
        match &mut piece.content {
            Content::Text(text) => {
                let mut collapsed = String::with_capacity(text.len());
                for character in text.chars() {
                    if character == ' ' {
                        if !is_after_space {
                            collapsed.push(' ');
                        }
                        is_after_space = true;
                    } else {
                        collapsed.push(character);
                        is_after_space = false;
                    }
                }
                if collapsed.is_empty() {
                    continue;
                }
                if !is_after_space || collapsed != " " {
                    if breaks > 0 {
                        end_line(&mut paragraph, &mut paragraphs, breaks);
                    }
                    breaks = 0;
                }
                *text = collapsed;
            }
            Content::Break => {
                breaks += 1;
                is_after_space = true;
                continue;
            }
            _ => {
                if breaks > 0 {
                    end_line(&mut paragraph, &mut paragraphs, breaks);
                }
                breaks = 0;
                is_after_space = false;
            }
        }
        paragraph.push(piece);
    }
    trim_end(&mut paragraph);
    if has_content(&paragraph) {
        paragraphs.push(paragraph);
    }
    paragraphs
}

/// Ends a line within a paragraph or, after two breaks or more, the paragraph.
fn end_line(paragraph: &mut Vec<Piece>, paragraphs: &mut Vec<Vec<Piece>>, breaks: usize) {
    trim_end(paragraph);
    if !has_content(paragraph) {
        paragraph.clear();
        return;
    }
    if breaks >= 2 {
        paragraphs.push(mem::take(paragraph));
    } else {
        paragraph.push(Piece {
            content: Content::Break,
            formats: Formats::default(),
            link: None,
        });
    }
}

fn trim_end(pieces: &mut Vec<Piece>) {
    while let Some(last) = pieces.last_mut() {
        match &mut last.content {
            Content::Text(text) => {
                let trimmed = text.trim_end_matches(' ').len();
                if let Some(kept) = text.get(..trimmed) {
                    *text = kept.to_string();
                }
                if !text.is_empty() {
                    return;
                }
                pieces.pop();
            }
            _ => return,
        }
    }
}

fn has_content(pieces: &[Piece]) -> bool {
    pieces
        .iter()
        .any(|piece| !piece.is_space() && !matches!(piece.content, Content::Break))
}

/// Puts the paragraphs that Word makes items of in lists, nested by their levels.
fn group_word_items(blocks: Vec<Block>) -> Vec<Block> {
    let mut grouped = Vec::new();
    let mut items = Vec::new();
    for block in blocks {
        match block {
            Block::WordItem(item) => items.push(item),
            block => {
                grouped.extend(word_lists(mem::take(&mut items)));
                grouped.push(block);
            }
        }
    }
    grouped.extend(word_lists(items));
    grouped
}

fn word_lists(items: Vec<WordItem>) -> Vec<Block> {
    let mut lists = Vec::new();
    let mut open: Vec<(usize, String, List)> = Vec::new();
    for item in items {
        let level = item.level.min(DEEPEST_NESTING);
        while open
            .last()
            .is_some_and(|(open_level, ..)| *open_level > level)
        {
            close_word_list(&mut open, &mut lists);
        }
        let is_other_list = open.last().is_some_and(|(open_level, list, open_list)| {
            *open_level == level
                && (open_list.is_numbered != item.is_numbered || level == 1 && *list != item.list)
        });
        if is_other_list {
            close_word_list(&mut open, &mut lists);
        }
        if open
            .last()
            .is_none_or(|(open_level, ..)| *open_level < level)
        {
            let list = List {
                is_numbered: item.is_numbered,
                start: item.start,
                items: Vec::new(),
            };
            open.push((level, item.list.clone(), list));
        }
        if let Some((_, _, list)) = open.last_mut() {
            list.items.push(Item {
                task: None,
                blocks: item.blocks,
            });
        }
    }
    while !open.is_empty() {
        close_word_list(&mut open, &mut lists);
    }
    lists
}

fn close_word_list(open: &mut Vec<(usize, String, List)>, lists: &mut Vec<Block>) {
    let Some((_, _, list)) = open.pop() else {
        return;
    };
    let block = Block::List(list);
    match open.last_mut() {
        Some((_, _, parent)) => add_to_last_item(&mut parent.items, vec![block]),
        None => lists.push(block),
    }
}

fn add_to_last_item(items: &mut Vec<Item>, blocks: Vec<Block>) {
    match items.last_mut() {
        Some(item) => item.blocks.extend(blocks),
        None => items.push(Item { task: None, blocks }),
    }
}

/// Whether Word's marker of an item is a number or letter, and the number it starts from.
fn word_marker(marker: &str) -> (bool, u64) {
    let marker = marker.trim();
    let core = marker.trim_start_matches('(').trim_end_matches(['.', ')']);
    if !core.is_empty() && core.chars().all(|character| character.is_ascii_digit()) {
        return (true, list_start(core));
    }
    let is_letters = !core.is_empty()
        && core.len() <= 6
        && core
            .chars()
            .all(|character| character.is_ascii_alphabetic());
    (is_letters && core != marker, 1)
}

/// Markdown numbers have at most nine digits.
fn list_start(number: &str) -> u64 {
    number
        .parse::<u64>()
        .map_or(1, |number| number.min(999_999_999))
}

struct Converter<'a> {
    rules: StyleRules,
    footnotes: Footnotes,
    work: &'a Cell<usize>,
    labels: HashMap<*const Node, String>,
    queued: Vec<(String, Rc<Node>)>,
    pictures_left_out: usize,
    is_source: bool,
    marker: Option<String>,
    parents_with_rules_read: RefCell<HashSet<*const Node>>,
    rules_before_notes: RefCell<HashSet<*const Node>>,
    below: RefCell<HashMap<*const Node, Below>>,
}

#[derive(Clone, Copy, Default)]
struct Below {
    has_text: bool,
    has_note: bool,
}

impl<'a> Converter<'a> {
    fn new(document: &Rc<Node>, work: &'a Cell<usize>) -> Self {
        let mut rules = StyleRules::default();
        let mut stack = vec![document.clone()];
        while let Some(node) = stack.pop() {
            if node.name() == Some("style") {
                rules.read(&node.style_sheet());
            }
            stack.extend(node.children());
        }
        Self {
            rules,
            footnotes: Footnotes::find(document, work),
            work,
            labels: HashMap::new(),
            queued: Vec::new(),
            pictures_left_out: 0,
            is_source: false,
            marker: None,
            parents_with_rules_read: RefCell::default(),
            rules_before_notes: RefCell::default(),
            below: RefCell::default(),
        }
    }

    fn declared(&self, node: &Node) -> Declared {
        let mut declared = Declared::default();
        if let Some(classes) = node.attribute("class") {
            for class in classes.split_whitespace() {
                if let Some(rules) = self.rules.by_class.get(class) {
                    add_work(self.work, rules.len());
                    declared.read(rules);
                }
                let class = class.to_ascii_lowercase();
                if class.starts_with("msocom") || class == "msocommentreference" {
                    declared.is_comment = true;
                }
                if class == "msodel" {
                    declared.is_hidden = true;
                }
            }
        }
        if let Some(style) = node.attribute("style") {
            add_work(self.work, style.len());
            declared.read(&declarations(&style));
        }
        declared
    }

    /// Whether to leave an element out, with what's in it.
    fn skips(&self, node: &Rc<Node>, declared: &Declared) -> bool {
        let Some(name) = node.name() else {
            return true;
        };
        is_skipped(name)
            || declared.is_hidden
            || declared.is_comment
            || self.footnotes.is_note.contains(&key(node))
            || self.footnotes.back_links.contains(&key(node))
            || name == "a"
                && node
                    .attribute("href")
                    .is_some_and(|href| href.trim_start().starts_with("#_msocom"))
            || name == "hr" && self.is_before_notes(node)
    }

    /// Whether only notes and rules follow a rule, which separates them from the text above.
    fn is_before_notes(&self, rule: &Rc<Node>) -> bool {
        let Some(parent) = rule.parent() else {
            return false;
        };
        if self
            .parents_with_rules_read
            .borrow_mut()
            .insert(key(&parent))
        {
            let mut after = Below::default();
            for child in parent.children().iter().rev() {
                if child.name() == Some("hr") && after.has_note && !after.has_text {
                    self.rules_before_notes.borrow_mut().insert(key(child));
                }
                let below = self.below(child);
                after.has_text |= below.has_text;
                after.has_note |= below.has_note;
            }
        }
        self.rules_before_notes.borrow().contains(&key(rule))
    }

    /// Whether there's text or a picture in a node, and whether there's a note, which is read
    /// once for each node.
    fn below(&self, node: &Rc<Node>) -> Below {
        let mut stack = vec![(node.clone(), false)];
        while let Some((current, are_children_read)) = stack.pop() {
            if self.below.borrow().contains_key(&key(&current)) {
                continue;
            }
            add_work(self.work, 1);
            let own = match &current.data {
                NodeData::Text(text) => Some(Below {
                    has_text: !text.borrow().trim().is_empty(),
                    has_note: false,
                }),
                NodeData::Element { .. } if self.footnotes.is_note.contains(&key(&current)) => {
                    Some(Below {
                        has_text: false,
                        has_note: true,
                    })
                }
                NodeData::Element { .. } if current.name() == Some("img") => Some(Below {
                    has_text: true,
                    has_note: false,
                }),
                NodeData::Element { .. } => None,
                _ => Some(Below::default()),
            };
            let children = current.children();
            let below = match own {
                Some(own) => own,
                None if !are_children_read => {
                    stack.push((current, true));
                    stack.extend(children.into_iter().map(|child| (child, false)));
                    continue;
                }
                None => {
                    let below = self.below.borrow();
                    let mut sum = Below::default();
                    for child in &children {
                        let child = below.get(&key(child)).copied().unwrap_or_default();
                        sum.has_text |= child.has_text;
                        sum.has_note |= child.has_note;
                    }
                    sum
                }
            };
            self.below.borrow_mut().insert(key(&current), below);
        }
        self.below
            .borrow()
            .get(&key(node))
            .copied()
            .unwrap_or_default()
    }

    fn walk_children(&mut self, node: &Rc<Node>, context: &Context, blocks: &mut Blocks) {
        for child in node.children() {
            self.walk(&child, context, blocks);
        }
    }

    fn walk(&mut self, node: &Rc<Node>, context: &Context, blocks: &mut Blocks) {
        add_work(self.work, 1);
        match &node.data {
            NodeData::Text(text) => blocks.text(&text.borrow(), context),
            NodeData::Document => self.walk_children(node, context, blocks),
            NodeData::Element { .. } if context.depth > DEEPEST_ELEMENT => {
                blocks.text(&node.text(), context);
            }
            NodeData::Element { .. } => self.element(node, &context.deeper(), blocks),
            NodeData::Other => {}
        }
    }

    fn element(&mut self, node: &Rc<Node>, context: &Context, blocks: &mut Blocks) {
        let declared = self.declared(node);
        if self.skips(node, &declared) {
            return;
        }
        let Some(name) = node.name() else {
            return;
        };
        if declared.is_list_marker {
            self.marker = Some(node.text());
            return;
        }
        let is_outer_block = is_block(name) && !context.is_in_block;
        if declared.is_preformatted && is_block(name) || declared.is_monospace && is_outer_block {
            self.is_source = true;
        }
        let mut context = context.clone();
        let holds_blocks = is_block(name)
            || matches!(
                name,
                "h1" | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "ul"
                    | "ol"
                    | "menu"
                    | "dir"
                    | "blockquote"
                    | "table"
                    | "pre"
            );
        if holds_blocks && !matches!(name, "html" | "body") {
            context.is_in_block = true;
        }
        match name {
            "b" | "strong" => {
                let is_wrapper = node
                    .attribute("id")
                    .is_some_and(|id| id.starts_with("docs-internal-guid"));
                context.set(Format::Bold, !is_wrapper);
            }
            "i" | "em" => context.set(Format::Italic, true),
            "s" | "strike" | "del" => context.set(Format::Strikethrough, true),
            "code" | "tt" | "kbd" | "samp" => context.set(Format::Code, true),
            _ => {}
        }
        if let Some(bold) = declared.bold {
            context.set(Format::Bold, bold);
        }
        if let Some(italic) = declared.italic {
            context.set(Format::Italic, italic);
        }
        if declared.is_struck {
            context.set(Format::Strikethrough, true);
        }
        match name {
            "br" => blocks.push(Content::Break, &context),
            "img" => self.picture(node, &context, blocks),
            "input" => {
                let is_checkbox = node
                    .attribute("type")
                    .is_some_and(|kind| kind.eq_ignore_ascii_case("checkbox"));
                if is_checkbox {
                    let is_checked = node.attribute("checked").is_some();
                    blocks.push(Content::Checkbox(is_checked), &context);
                }
            }
            "a" => {
                if let Some(label) = self.reference(node) {
                    blocks.push(Content::Reference(label), &context);
                    return;
                }
                if let Some(link) = node.attribute("href").and_then(|href| link(&href)) {
                    context.link = Some(link.into());
                }
                self.walk_children(node, &context, blocks);
            }
            "hr" => blocks.block(Block::Rule),
            "pre" => self.code(node, blocks),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = name
                    .get(1..)
                    .and_then(|level| level.parse().ok())
                    .unwrap_or(1);
                context.is_in_heading = true;
                let mut inside = Blocks::default();
                self.walk_children(node, &context, &mut inside);
                let pieces = flatten(inside.finish());
                blocks.flush();
                if has_content(&pieces) {
                    blocks.block(Block::Heading(level, pieces));
                }
            }
            "ul" | "ol" | "menu" | "dir" => {
                blocks.flush();
                let list = self.list(node, name == "ol", &context);
                blocks.extend(list);
            }
            "blockquote" => {
                blocks.flush();
                let mut inside = Blocks::default();
                self.walk_children(node, &context.nested(), &mut inside);
                let inside = inside.finish();
                if context.nesting >= DEEPEST_NESTING {
                    blocks.extend(inside);
                } else if !inside.is_empty() {
                    blocks.block(Block::Quote(inside));
                }
            }
            "table" => {
                blocks.flush();
                let table = self.table(node, &context);
                blocks.extend(table);
            }
            "p" if declared.word_list.is_some() => {
                blocks.flush();
                let marker = self.marker.take();
                let mut inside = Blocks::default();
                self.walk_children(node, &context, &mut inside);
                let item_marker = mem::replace(&mut self.marker, marker).unwrap_or_default();
                let (is_numbered, start) = word_marker(&item_marker);
                let (list, level) = declared.word_list.unwrap_or_default();
                blocks.block(Block::WordItem(WordItem {
                    list,
                    level,
                    is_numbered,
                    start,
                    blocks: inside.finish(),
                }));
            }
            _ if is_block(name) => {
                blocks.flush();
                self.walk_children(node, &context, blocks);
                blocks.flush();
            }
            _ => self.walk_children(node, &context, blocks),
        }
    }

    fn picture(&mut self, node: &Rc<Node>, context: &Context, blocks: &mut Blocks) {
        let alt = node.attribute("alt").unwrap_or_default();
        let alt = alt.split_whitespace().collect::<Vec<_>>().join(" ");
        // Pages that load pictures late have the real address in `data-src`.
        let source = ["src", "data-src"]
            .into_iter()
            .filter_map(|attribute| node.attribute(attribute))
            .map(|source| address(&source))
            .find(|source| is_on_the_web(source));
        match source {
            Some(source) => blocks.push(Content::Picture { alt, source }, context),
            None => {
                self.pictures_left_out += 1;
                blocks.text(&alt, context);
            }
        }
    }

    /// The label of a footnote reference, with its note queued to come after the text. Labels count
    /// up from 1 until [`PastedHtml::labeled`] chooses the ones the draft doesn't have.
    fn reference(&mut self, link: &Rc<Node>) -> Option<String> {
        let note = self.footnotes.notes.get(&key(link))?.clone();
        if let Some(label) = self.labels.get(&key(&note)) {
            return Some(label.clone());
        }
        let label = (self.queued.len() + 1).to_string();
        self.labels.insert(key(&note), label.clone());
        self.queued.push((label.clone(), note));
        Some(label)
    }

    fn code(&mut self, node: &Rc<Node>, blocks: &mut Blocks) {
        let text = node.text().replace('\u{a0}', " ");
        let text = text.trim_end_matches(['\n', '\r', ' ', '\t']);
        let text = text.trim_start_matches(['\n', '\r']);
        if text.is_empty() {
            return;
        }
        let classes = [
            Some(node.clone()),
            node.children()
                .into_iter()
                .find(|child| child.name() == Some("code")),
        ]
        .into_iter()
        .flatten()
        .filter_map(|node| node.attribute("class"))
        .collect::<Vec<_>>()
        .join(" ");
        let info = classes
            .split_whitespace()
            .find_map(|class| {
                class
                    .strip_prefix("language-")
                    .or_else(|| class.strip_prefix("lang-"))
            })
            .unwrap_or("")
            .chars()
            .filter(|character| character.is_alphanumeric() || "+-_#.".contains(*character))
            .collect();
        blocks.block(Block::Code {
            info,
            text: text.to_string(),
        });
    }

    fn list(&mut self, node: &Rc<Node>, is_numbered: bool, context: &Context) -> Vec<Block> {
        let start = node
            .attribute("start")
            .map_or(1, |start| list_start(start.trim()));
        let context = context.nested();
        let mut items: Vec<Item> = Vec::new();
        for child in node.children() {
            let name = child.name();
            if child.is_element() && self.skips(&child, &self.declared(&child)) {
                continue;
            }
            match name {
                Some("li") => items.push(self.item(&child, &context)),
                Some("ul" | "ol") => {
                    let mut inside = Blocks::default();
                    self.walk(&child, &context, &mut inside);
                    add_to_last_item(&mut items, inside.finish());
                }
                _ => {
                    let mut inside = Blocks::default();
                    self.walk(&child, &context, &mut inside);
                    let inside = inside.finish();
                    if !inside.is_empty() {
                        add_to_last_item(&mut items, inside);
                    }
                }
            }
        }
        if items.is_empty() {
            return Vec::new();
        }
        if context.nesting > DEEPEST_NESTING {
            return items.into_iter().flat_map(|item| item.blocks).collect();
        }
        vec![Block::List(List {
            is_numbered,
            start,
            items,
        })]
    }

    fn item(&mut self, node: &Rc<Node>, context: &Context) -> Item {
        let mut inside = Blocks::default();
        self.walk_children(node, &context.deeper(), &mut inside);
        let mut blocks = inside.finish();
        let is_checkbox = node
            .attribute("role")
            .is_some_and(|role| role == "checkbox");
        let mut task = node
            .attribute("aria-checked")
            .filter(|_| is_checkbox)
            .map(|checked| checked == "true");
        if let Some(Block::Paragraph(pieces)) = blocks.first_mut()
            && let Some(Piece {
                content: Content::Checkbox(is_checked),
                ..
            }) = pieces.first()
        {
            task = Some(*is_checked);
            pieces.remove(0);
            let cleaned = paragraphs(mem::take(pieces));
            blocks.remove(0);
            for (index, paragraph) in cleaned.into_iter().enumerate() {
                blocks.insert(index, Block::Paragraph(paragraph));
            }
        }
        Item { task, blocks }
    }

    fn table(&mut self, node: &Rc<Node>, context: &Context) -> Vec<Block> {
        let mut rows: Vec<Vec<Vec<Block>>> = Vec::new();
        let mut caption = Vec::new();
        let mut stack = node.children();
        stack.reverse();
        while let Some(child) = stack.pop() {
            if !child.is_element() || self.skips(&child, &self.declared(&child)) {
                continue;
            }
            match child.name() {
                Some("thead" | "tbody" | "tfoot") => {
                    stack.extend(child.children().into_iter().rev());
                }
                Some("tr") => rows.push(self.row(&child, context)),
                Some("caption") => {
                    let mut inside = Blocks::default();
                    self.walk_children(&child, context, &mut inside);
                    caption.extend(inside.finish());
                }
                _ => {}
            }
        }
        rows.retain(|row| !row.is_empty());
        if let [row] = rows.as_mut_slice()
            && let [cell] = row.as_mut_slice()
        {
            caption.append(cell);
            return caption;
        }
        if rows.is_empty() {
            return caption;
        }
        let rows = rows
            .into_iter()
            .map(|row| row.into_iter().map(flatten).collect())
            .collect();
        caption.push(Block::Table(rows));
        caption
    }

    fn row(&mut self, node: &Rc<Node>, context: &Context) -> Vec<Vec<Block>> {
        let mut cells = Vec::new();
        for cell in node.children() {
            if !matches!(cell.name(), Some("td" | "th")) || self.skips(&cell, &self.declared(&cell))
            {
                continue;
            }
            let mut inside = Blocks::default();
            self.walk_children(&cell, &context.deeper(), &mut inside);
            cells.push(inside.finish());
            let span = cell
                .attribute("colspan")
                .and_then(|span| span.trim().parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, MOST_COLUMNS);
            for _ in 1..span {
                cells.push(Vec::new());
            }
            if cells.len() >= MOST_COLUMNS {
                break;
            }
        }
        cells.truncate(MOST_COLUMNS);
        cells
    }
}

fn is_on_the_web(address: &str) -> bool {
    let lowercase = address.get(..8).unwrap_or(address).to_ascii_lowercase();
    lowercase.starts_with("http://") || lowercase.starts_with("https://")
}

/// An address as a browser reads it from an attribute, without control characters such as line
/// breaks, which would end the link or image in markdown.
fn address(attribute: &str) -> String {
    let address: String = attribute
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    address.trim().to_string()
}

/// The address of a link, unless it leads nowhere a draft can go.
fn link(href: &str) -> Option<String> {
    let href = address(href);
    let scheme = href.split(':').next().unwrap_or("").to_ascii_lowercase();
    let is_useless = href.is_empty()
        || href.starts_with('#')
        || href.contains(':') && matches!(scheme.as_str(), "javascript" | "vbscript" | "data");
    (!is_useless).then_some(href)
}

/// The text of some blocks on one line, as a table cell or heading holds it.
fn flatten(blocks: Vec<Block>) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut stack: Vec<Block> = blocks.into_iter().rev().collect();
    while let Some(block) = stack.pop() {
        let space = |pieces: &mut Vec<Piece>| {
            pieces.push(Piece {
                content: Content::Text(" ".into()),
                formats: Formats::default(),
                link: None,
            });
        };
        match block {
            Block::Paragraph(mut more) | Block::Heading(_, mut more) => {
                space(&mut pieces);
                pieces.append(&mut more);
            }
            Block::Code { text, .. } => {
                space(&mut pieces);
                pieces.push(Piece {
                    content: Content::Text(text),
                    formats: Formats::default().with(Format::Code),
                    link: None,
                });
            }
            Block::Rule => {}
            Block::Quote(more) | Block::WordItem(WordItem { blocks: more, .. }) => {
                stack.extend(more.into_iter().rev());
            }
            Block::List(list) => {
                let more = list.items.into_iter().flat_map(|item| item.blocks);
                stack.extend(more.collect::<Vec<_>>().into_iter().rev());
            }
            Block::Table(rows) => {
                for cell in rows.into_iter().flatten() {
                    space(&mut pieces);
                    pieces.extend(cell);
                }
            }
        }
    }
    let pieces = pieces.into_iter().map(|mut piece| {
        if let Content::Break = piece.content {
            piece.content = Content::Text(" ".into());
        }
        if let Content::Text(text) = &mut piece.content {
            *text = text.replace(['\n', '\r', '\t'], " ");
        }
        piece
    });
    paragraphs(pieces.collect())
        .into_iter()
        .reduce(|mut all, paragraph| {
            all.push(Piece {
                content: Content::Text(" ".into()),
                formats: Formats::default(),
                link: None,
            });
            all.extend(paragraph);
            all
        })
        .unwrap_or_default()
}

fn write_blocks(blocks: &[Block]) -> String {
    let mut written = Vec::new();
    let mut previous: Option<&Block> = None;
    let mut is_other_marker = false;
    for block in blocks {
        // Markdown joins two lists in a row, unless their markers differ.
        is_other_marker = match (previous, block) {
            (Some(Block::List(before)), Block::List(list))
                if before.is_numbered == list.is_numbered =>
            {
                !is_other_marker
            }
            _ => false,
        };
        let block_text = match block {
            Block::List(list) => write_list(list, is_other_marker),
            _ => write_block(block),
        };
        if !block_text.is_empty() {
            written.push(block_text);
            previous = Some(block);
        }
    }
    written.join("\n\n")
}

fn write_block(block: &Block) -> String {
    match block {
        Block::Paragraph(pieces) => write_inline(pieces, Place::Paragraph),
        Block::Heading(level, pieces) => {
            let mut text = write_inline(pieces, Place::Heading);
            if text.ends_with('#') && !text.ends_with("\\#") {
                let kept = text.len() - 1;
                text = format!("{}\\#", text.get(..kept).unwrap_or(""));
            }
            format!("{} {text}", "#".repeat((*level).clamp(1, 6)))
        }
        Block::Code { info, text } => {
            let fence = "`".repeat(longest_run(text, '`').max(2) + 1);
            format!("{fence}{info}\n{text}\n{fence}")
        }
        Block::Rule => "***".into(),
        Block::Quote(blocks) => indent(&write_blocks(blocks), "> ", "> "),
        Block::List(list) => write_list(list, false),
        Block::Table(rows) => write_table(rows),
        Block::WordItem(item) => write_blocks(&item.blocks),
    }
}

fn write_list(list: &List, is_other_marker: bool) -> String {
    let mut is_loose = false;
    let items: Vec<String> = list
        .items
        .iter()
        .zip(list.start..)
        .map(|(item, number)| {
            let number = number.min(999_999_999);
            let marker = match (list.is_numbered, is_other_marker) {
                (true, false) => format!("{number}."),
                (true, true) => format!("{number})"),
                (false, false) => "-".into(),
                (false, true) => "*".into(),
            };
            let mut content = String::new();
            for (index, block) in item.blocks.iter().enumerate() {
                let written = write_block(block);
                if written.is_empty() {
                    continue;
                }
                if !content.is_empty() {
                    let previous = index.checked_sub(1).and_then(|index| item.blocks.get(index));
                    let can_follow_closely = matches!(previous, Some(Block::Paragraph(_)))
                        && matches!(block, Block::List(nested) if !nested.is_numbered || nested.start == 1);
                    if can_follow_closely {
                        content.push('\n');
                    } else {
                        is_loose = true;
                        content.push_str("\n\n");
                    }
                }
                content.push_str(&written);
            }
            let task = match item.task {
                Some(true) => " [x]",
                Some(false) => " [ ]",
                None => "",
            };
            let first = format!("{marker}{task} ");
            let rest = " ".repeat(marker.len() + 1);
            if content.is_empty() {
                return first.trim_end().to_string();
            }
            indent(&content, &first, &rest)
        })
        .collect();
    items.join(if is_loose { "\n\n" } else { "\n" })
}

fn write_table(rows: &[Vec<Vec<Piece>>]) -> String {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0).max(1);
    let mut lines = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let cells = (0..columns).map(|column| {
            row.get(column)
                .map(|pieces| write_inline(pieces, Place::Cell))
                .unwrap_or_default()
        });
        lines.push(format!("| {} |", cells.collect::<Vec<_>>().join(" | ")));
        if index == 0 {
            lines.push(format!("|{}", " --- |".repeat(columns)));
        }
    }
    lines.join("\n")
}

/// Puts a prefix before each line, with another before the first. Empty lines get the prefix
/// without the spaces at its end.
fn indent(text: &str, first: &str, rest: &str) -> String {
    let mut indented = String::with_capacity(text.len() + first.len());
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            indented.push('\n');
        }
        let prefix = if index == 0 { first } else { rest };
        if line.is_empty() {
            indented.push_str(prefix.trim_end());
        } else {
            indented.push_str(prefix);
            indented.push_str(line);
        }
    }
    indented
}

fn longest_run(text: &str, wanted: char) -> usize {
    let mut longest = 0;
    let mut run = 0;
    for character in text.chars() {
        run = if character == wanted { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    longest
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Paragraph,
    Heading,
    Cell,
    LinkText,
}

/// A part of a paragraph as markdown writes it: a character, or something with symbols of its
/// own.
#[derive(Clone, Debug)]
enum Unit {
    Character(char),
    Code(String),
    Link { units: Vec<Spot>, address: Rc<str> },
    Picture { alt: String, source: String },
    Reference(String),
    Break,
}

#[derive(Clone, Debug)]
struct Spot {
    unit: Unit,
    formats: Formats,
}

impl Spot {
    /// The characters on each side of it, for the rules on where formatting can start and end.
    fn edges(&self) -> (char, char) {
        match &self.unit {
            Unit::Character(character) => (*character, *character),
            Unit::Code(_) => ('`', '`'),
            Unit::Link { .. } => ('[', ')'),
            Unit::Picture { .. } => ('!', ')'),
            Unit::Reference(_) => ('[', ']'),
            Unit::Break => ('\n', '\n'),
        }
    }
}

const EMPHASIS: [Format; 3] = [Format::Bold, Format::Italic, Format::Strikethrough];

fn symbols(format: Format) -> &'static str {
    match format {
        Format::Bold => "**",
        Format::Italic => "*",
        Format::Strikethrough => "~~",
        Format::Code => "`",
    }
}

fn write_inline(pieces: &[Piece], place: Place) -> String {
    let mut characters = Vec::new();
    for piece in pieces {
        let (unit_formats, link) = (piece.formats, piece.link.clone());
        let mut add = |unit: Unit, formats: Formats| characters.push((unit, formats, link.clone()));
        match &piece.content {
            Content::Text(text) => {
                for character in text.chars() {
                    add(Unit::Character(character), unit_formats);
                }
            }
            Content::Break if matches!(place, Place::Paragraph) => {
                add(Unit::Break, Formats::default())
            }
            Content::Break => add(Unit::Character(' '), unit_formats),
            Content::Picture { alt, source } => add(
                Unit::Picture {
                    alt: alt.clone(),
                    source: source.clone(),
                },
                unit_formats,
            ),
            Content::Reference(label) => add(Unit::Reference(label.clone()), unit_formats),
            Content::Checkbox(_) => {}
        }
    }
    let spots = spots(characters, true);
    let dollars = pieces
        .iter()
        .map(|piece| match &piece.content {
            Content::Text(text) => text.matches('$').count(),
            _ => 0,
        })
        .sum::<usize>();
    let mut writer = Writer {
        text: String::new(),
        place,
        is_line_start: place == Place::Paragraph,
        line_digits: Some(0),
        has_dollars: dollars > 1,
    };
    writer.write(&spots);
    writer.text
}

/// Groups characters into code and links, and sets the formatting where markdown can write it.
fn spots(characters: Vec<(Unit, Formats, Option<Rc<str>>)>, has_links: bool) -> Vec<Spot> {
    let mut spots: Vec<Spot> = Vec::new();
    let mut characters = characters.into_iter().peekable();
    while let Some((unit, formats, link)) = characters.next() {
        if let (true, Some(address)) = (has_links, link.clone())
            && !matches!(unit, Unit::Break)
        {
            let mut inside: Vec<(Unit, Formats, Option<Rc<str>>)> = vec![(unit, formats, None)];
            while let Some((unit, formats, _)) = characters.next_if(|(unit, _, next)| {
                next.as_deref() == Some(&*address) && !matches!(unit, Unit::Break)
            }) {
                inside.push((unit, formats, None));
            }
            let is_blank = inside
                .iter()
                .all(|(unit, ..)| matches!(unit, Unit::Character(character) if character.is_whitespace()));
            if is_blank {
                spots.extend(
                    inside
                        .into_iter()
                        .map(|(unit, formats, _)| Spot { unit, formats }),
                );
                continue;
            }
            let shared = inside
                .iter()
                .fold(emphasis(formats), |all, (_, formats, _)| {
                    shared(all, *formats)
                });
            let inside = inside
                .into_iter()
                .map(|(unit, formats, _)| (unit, without(formats, shared), None))
                .collect();
            spots.push(Spot {
                unit: Unit::Link {
                    units: self::spots(inside, false),
                    address,
                },
                formats: shared,
            });
            continue;
        }
        if formats.contains(Format::Code) && matches!(unit, Unit::Character(_)) {
            let mut code = Vec::new();
            if let Unit::Character(character) = unit {
                code.push(character);
            }
            while let Some((Unit::Character(character), ..)) =
                characters.next_if(|(unit, next_formats, next)| {
                    matches!(unit, Unit::Character(_))
                        && next_formats.contains(Format::Code)
                        && (!has_links || *next == link)
                })
            {
                code.push(character);
            }
            let outside = emphasis(formats);
            let leading = code
                .iter()
                .take_while(|character| character.is_whitespace())
                .count();
            let trailing = code
                .iter()
                .skip(leading)
                .rev()
                .take_while(|character| character.is_whitespace())
                .count();
            let middle_end = code.len() - trailing;
            let push_spaces = |count: usize, spots: &mut Vec<Spot>| {
                for _ in 0..count {
                    spots.push(Spot {
                        unit: Unit::Character(' '),
                        formats: outside,
                    });
                }
            };
            push_spaces(leading, &mut spots);
            let middle: String = code
                .get(leading..middle_end)
                .unwrap_or(&[])
                .iter()
                .collect();
            if !middle.is_empty() {
                spots.push(Spot {
                    unit: Unit::Code(middle),
                    formats: outside,
                });
            }
            push_spaces(trailing, &mut spots);
            continue;
        }
        spots.push(Spot {
            unit,
            formats: emphasis(formats),
        });
    }
    for format in EMPHASIS {
        fit_format(&mut spots, format);
    }
    spots
}

fn emphasis(formats: Formats) -> Formats {
    formats.without(Format::Code)
}

fn shared(one: Formats, other: Formats) -> Formats {
    let formats = Format::ALL.into_iter();
    let shared = formats.filter(|format| one.contains(*format) && other.contains(*format));
    shared.fold(Formats::default(), Formats::with)
}

fn without(formats: Formats, taken: Formats) -> Formats {
    let all = Format::ALL.into_iter();
    all.filter(|format| taken.contains(*format))
        .fold(formats, Formats::without)
}

/// Takes a format off the spaces at the ends of each stretch that has it, and off a stretch whose
/// symbols markdown wouldn't read as formatting there, such as `**"a"**b`.
fn fit_format(spots: &mut [Spot], format: Format) {
    let mut start = 0;
    while start < spots.len() {
        let has = |index: usize, spots: &[Spot]| {
            spots.get(index).is_some_and(|spot| {
                spot.formats.contains(format) && !matches!(spot.unit, Unit::Break)
            })
        };
        if !has(start, spots) {
            start += 1;
            continue;
        }
        let mut end = start;
        while has(end + 1, spots) {
            end += 1;
        }
        let is_space = |spot: &Spot| matches!(spot.unit, Unit::Character(character) if character.is_whitespace());
        let mut first = start;
        let mut last = end;
        while first <= last && spots.get(first).is_some_and(is_space) {
            first += 1;
        }
        while last > first && spots.get(last).is_some_and(is_space) {
            last -= 1;
        }
        let before = start
            .checked_sub(1)
            .and_then(|index| spots.get(index))
            .map(|spot| spot.edges().1);
        let after = spots.get(end + 1).map(|spot| spot.edges().0);
        let before = if first > start { Some(' ') } else { before };
        let after = if last < end { Some(' ') } else { after };
        let fits = first <= last
            && can_open(before, spots.get(first).map(|spot| spot.edges().0))
            && can_close(spots.get(last).map(|spot| spot.edges().1), after);
        for (index, spot) in spots.iter_mut().enumerate().take(end + 1).skip(start) {
            if !fits || index < first || index > last {
                spot.formats = spot.formats.without(format);
            }
        }
        start = end + 1;
    }
}

fn is_space_or_punctuation(character: Option<char>) -> bool {
    character.is_none_or(|character| character.is_whitespace() || is_punctuation(character))
}

/// Whether symbols between two characters can start formatting, as CommonMark's rule for
/// left-flanking symbols says.
fn can_open(before: Option<char>, after: Option<char>) -> bool {
    let Some(after) = after else {
        return false;
    };
    !after.is_whitespace() && (!is_punctuation(after) || is_space_or_punctuation(before))
}

fn can_close(before: Option<char>, after: Option<char>) -> bool {
    let Some(before) = before else {
        return false;
    };
    !before.is_whitespace() && (!is_punctuation(before) || is_space_or_punctuation(after))
}

struct Writer {
    text: String,
    place: Place,
    is_line_start: bool,
    /// How many digits the line has, if that's all it has.
    line_digits: Option<usize>,
    has_dollars: bool,
}

impl Writer {
    fn write(&mut self, spots: &[Spot]) {
        let mut open: Vec<Format> = Vec::new();
        for (index, spot) in spots.iter().enumerate() {
            let wanted = spot.formats;
            if let Some(first_unwanted) = open.iter().position(|format| !wanted.contains(*format)) {
                for format in open.drain(first_unwanted..).rev() {
                    self.symbols(symbols(format));
                }
            }
            // Symbols before a space can't start formatting, so formatting that had to end for
            // other symbols starts again after the space.
            let is_space =
                matches!(spot.unit, Unit::Character(character) if character.is_whitespace());
            let mut opening: Vec<(usize, Format)> = EMPHASIS
                .into_iter()
                .filter(|format| wanted.contains(*format) && !open.contains(format) && !is_space)
                .map(|format| (stretch_end(spots, index, format), format))
                .collect();
            opening.sort_by_key(|(end, _)| std::cmp::Reverse(*end));
            for (_, format) in opening {
                self.symbols(symbols(format));
                open.push(format);
            }
            self.unit(spots, index);
        }
        for format in open.into_iter().rev() {
            self.symbols(symbols(format));
        }
    }

    fn symbols(&mut self, symbols: &str) {
        self.text.push_str(symbols);
        self.is_line_start = false;
        self.line_digits = None;
    }

    fn unit(&mut self, spots: &[Spot], index: usize) {
        let Some(spot) = spots.get(index) else {
            return;
        };
        match &spot.unit {
            Unit::Character(character) => self.character(*character, spots, index),
            Unit::Code(code) => {
                let code = if self.place == Place::Cell {
                    code.replace('|', "\\|")
                } else {
                    code.clone()
                };
                let fence = "`".repeat(longest_run(&code, '`') + 1);
                let pad = if code.starts_with('`') || code.ends_with('`') {
                    " "
                } else {
                    ""
                };
                self.symbols(&format!("{fence}{pad}{code}{pad}{fence}"));
            }
            Unit::Link { units, address } => {
                self.symbols("[");
                let mut inside = Writer {
                    text: String::new(),
                    place: if self.place == Place::Cell {
                        Place::Cell
                    } else {
                        Place::LinkText
                    },
                    is_line_start: false,
                    line_digits: None,
                    has_dollars: self.has_dollars,
                };
                inside.write(units);
                let destination = destination(address, self.place == Place::Cell);
                self.symbols(&format!("{}]({destination})", inside.text));
            }
            Unit::Picture { alt, source } => {
                let alt: String = alt
                    .chars()
                    .flat_map(|character| {
                        let needs_escape = "[]\\*_`|".contains(character);
                        needs_escape.then_some('\\').into_iter().chain([character])
                    })
                    .collect();
                let destination = destination(source, self.place == Place::Cell);
                self.symbols(&format!("![{alt}]({destination})"));
            }
            Unit::Reference(label) => self.symbols(&format!("[^{label}]")),
            Unit::Break => {
                self.text.push('\n');
                self.is_line_start = true;
                self.line_digits = Some(0);
            }
        }
    }

    fn character(&mut self, character: char, spots: &[Spot], index: usize) {
        let previous = index.checked_sub(1).and_then(|index| spots.get(index));
        let next = spots.get(index + 1);
        let before = previous.map(|spot| spot.edges().1);
        let after = next.map(|spot| spot.edges().0);
        let is_space = |character: Option<char>| character.is_none_or(char::is_whitespace);
        let is_word = |character: Option<char>| character.is_some_and(char::is_alphanumeric);
        let is_line_end = after.is_none() || after == Some('\n');
        let at_start = self.is_line_start;
        let formats_of =
            |spot: Option<&Spot>| spot.map(|spot| emphasis(spot.formats)).unwrap_or_default();
        let formats = formats_of(spots.get(index));
        // A symbol with formatting, or next to where formatting starts or ends, would join the
        // symbols that write the formatting.
        let is_formatted = formats != Formats::default()
            || formats_of(previous) != formats
            || formats_of(next) != formats;
        let needs_escape = match character {
            '\\' => after.is_none_or(|after| after.is_ascii_punctuation() || after == '\n'),
            '`' | '[' => true,
            ']' => self.place == Place::LinkText,
            '|' => true,
            '*' | '~' => !(is_space(before) && is_space(after)) || at_start || is_formatted,
            '_' => {
                !(is_word(before) && is_word(after) || is_space(before) && is_space(after))
                    || at_start
                    || is_formatted
            }
            '$' => self.has_dollars,
            '<' => after.is_some_and(|after| after.is_ascii_alphabetic() || "/!?".contains(after)),
            '!' => matches!(
                next.map(|spot| &spot.unit),
                Some(Unit::Link { .. } | Unit::Reference(_))
            ),
            '&' => starts_reference(spots.get(index + 1..).unwrap_or(&[])),
            '#' | '+' | '-' | '=' => {
                at_start && (is_line_end || after == Some(' ') || after == Some(character))
            }
            '>' => at_start,
            '.' | ')' => {
                self.line_digits
                    .is_some_and(|digits| (1..=9).contains(&digits))
                    && (is_line_end || after == Some(' '))
            }
            _ => false,
        };
        if needs_escape {
            self.text.push('\\');
        }
        self.text.push(character);
        self.line_digits = match self.line_digits {
            Some(digits) if character.is_ascii_digit() => Some(digits + 1),
            _ => None,
        };
        self.is_line_start = false;
    }
}

/// Whether `&` before these would start a character reference, such as `&amp;`.
fn starts_reference(after: &[Spot]) -> bool {
    let mut length = 0;
    for spot in after.iter().take(32) {
        match spot.unit {
            Unit::Character(';') => return length > 0,
            Unit::Character(character) if character.is_ascii_alphanumeric() || character == '#' => {
                length += 1;
            }
            _ => return false,
        }
    }
    false
}

/// Where a stretch of a format that starts at a spot ends.
fn stretch_end(spots: &[Spot], start: usize, format: Format) -> usize {
    let mut end = start;
    while spots
        .get(end + 1)
        .is_some_and(|spot| spot.formats.contains(format))
    {
        end += 1;
    }
    end
}

fn destination(address: &str, is_in_cell: bool) -> String {
    let mut address = address.replace('\\', "%5C");
    if is_in_cell {
        address = address.replace('|', "%7C");
    }
    let needs_brackets = address
        .chars()
        .any(|character| character.is_whitespace() || "()<>".contains(character));
    if needs_brackets {
        format!("<{}>", address.replace('<', "%3C").replace('>', "%3E"))
    } else {
        address
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use pulldown_cmark::{Event, Parser, Tag, TagEnd};

    use super::*;

    fn markdown(html: &str) -> String {
        paste_from_html(html, "", "").text
    }

    fn escaped(text: &str) -> String {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    /// The text that markdown shows, and whether it has anything but paragraphs and line breaks.
    fn read(markdown: &str) -> (String, bool) {
        let mut text = String::new();
        let mut has_formatting = false;
        for event in Parser::new_ext(markdown, markdown::options()) {
            match event {
                Event::Text(more) => text.push_str(&more),
                Event::SoftBreak | Event::HardBreak => text.push('\n'),
                Event::Start(Tag::Paragraph) | Event::End(TagEnd::Paragraph) => {}
                _ => has_formatting = true,
            }
        }
        (text, has_formatting)
    }

    #[test]
    fn every_fixture_gives_its_markdown() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/html");
        let mut count = 0;
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|extension| extension != "html") {
                continue;
            }
            let html = fs::read_to_string(&path).unwrap();
            let expected = fs::read_to_string(path.with_extension("md")).unwrap();
            assert_eq!(markdown(&html) + "\n", expected, "{}", path.display());
            count += 1;
        }
        assert_eq!(count, 5);
    }

    #[test]
    fn text_with_symbols_stays_text() {
        for text in [
            "*a* and _b_ and __c__",
            "un*believ*able snake_case_name",
            "1. not a list",
            "12) nor this",
            "# not a heading",
            "#hashtag stays",
            "- not an item",
            "+ nor this",
            "* nor this",
            "> not a quote",
            "a > b",
            "[a](b) and [c]",
            "![a](b)",
            "`code` and ``more``",
            "<b>not bold</b> and <https://example.com>",
            "&amp; and &#42; and AT&T",
            "a\\b and \\* and end\\",
            "~~a~~ and ~b~",
            "$x$ and $y$",
            "***",
            "---",
            "___",
            "===",
            "| a | b |",
            "[^1] and [x]: y",
            "3 * 4 = 12",
            "Ｈｅｌｌｏ＊ 日本語の「テキスト」 café 👩‍👩‍👧",
        ] {
            let html = format!("<p>{}</p>", escaped(text));
            let pasted = markdown(&html);
            assert_eq!(
                read(&pasted),
                (text.to_string(), false),
                "{text:?} gave {pasted:?}"
            );
        }
    }

    #[test]
    fn lines_with_symbols_at_their_start_stay_text() {
        let lines = [
            "- a", "1. b", "# c", "> d", "=", "---", "+ e", "* f", "    g",
        ];
        let html = format!("<p>x<br>{}</p>", lines.map(escaped).join("<br>"));
        let pasted = markdown(&html);
        let expected = format!("x\n{}", lines.join("\n").replace("    g", "g"));
        assert_eq!(read(&pasted), (expected, false), "{pasted:?}");
    }

    #[test]
    fn formatting_becomes_symbols() {
        for (html, expected) in [
            ("<b>bold</b>", "**bold**"),
            (
                "<strong>a</strong> <em>b</em> <del>c</del>",
                "**a** *b* ~~c~~",
            ),
            ("<b>bold </b>text", "**bold** text"),
            ("text<b> bold</b>", "text **bold**"),
            ("<b> </b>", ""),
            ("<b>a<i>b</i></b>", "**a*b***"),
            ("<b><i>both</i></b>", "***both***"),
            ("<b>a</b><i>b</i>", "**a***b*"),
            ("<i>a <b>b</i> c</b>", "*a **b*** **c**"),
            ("un<b>believ</b>able", "un**believ**able"),
            ("<b>\"quoted\"</b>word", "\"quoted\"word"),
            ("<code>x</code>", "`x`"),
            ("<code>a`b</code>", "``a`b``"),
            ("<code>`a</code>", "`` `a ``"),
            ("<b><code>x</code></b>", "**`x`**"),
            ("<code> spaced </code>", "`spaced`"),
            ("<span style=\"font-weight:bold\">a</span>", "**a**"),
            ("<span style=\"font-weight: 700\">a</span>", "**a**"),
            ("<b style=\"font-weight:400\">a</b>", "a"),
            ("<span style=\"font-style:italic\">a</span>", "*a*"),
            ("<span style=\"font: bold 12px Arial\">a</span>", "**a**"),
            (
                "<span style=\"font: italic 700 12px/1.5 Arial\">a</span>",
                "***a***",
            ),
            (
                "<span style=\"font: 12px Avenir Next Demi Bold\">a</span>",
                "a",
            ),
            (
                "<span style=\"font: 12px 'Bold Italic Sans'\">a</span>",
                "a",
            ),
            (
                "<span style=\"text-decoration:line-through\">a</span>",
                "~~a~~",
            ),
            ("<b id=\"docs-internal-guid-123\">a</b>", "a"),
            (
                "<u>under</u> <font color=red>red</font> <mark>m</mark>",
                "under red m",
            ),
            ("<h2><b>Title</b></h2>", "## Title"),
            ("<h3>Rank #</h3>", "### Rank \\#"),
        ] {
            let pasted = markdown(&format!("<p>{html}</p>"));
            assert_eq!(pasted, expected, "{html}");
        }
    }

    #[test]
    fn symbols_give_the_formatting() {
        for (html, bold, italic) in [
            ("<b>a</b><i>b</i>", "a", "b"),
            ("<i>a</i><b>b</b>", "b", "a"),
            ("x<b>a</b><i>b</i>y", "a", "b"),
        ] {
            let pasted = markdown(&format!("<p>{html}</p>"));
            let mut formats = (String::new(), String::new());
            let (mut is_bold, mut is_italic) = (false, false);
            for event in Parser::new_ext(&pasted, markdown::options()) {
                match event {
                    Event::Start(Tag::Strong) => is_bold = true,
                    Event::End(TagEnd::Strong) => is_bold = false,
                    Event::Start(Tag::Emphasis) => is_italic = true,
                    Event::End(TagEnd::Emphasis) => is_italic = false,
                    Event::Text(text) if is_bold => formats.0.push_str(&text),
                    Event::Text(text) if is_italic => formats.1.push_str(&text),
                    _ => {}
                }
            }
            assert_eq!(
                formats,
                (bold.into(), italic.into()),
                "{html} gave {pasted}"
            );
        }
    }

    #[test]
    fn links_keep_their_addresses() {
        for (html, expected) in [
            ("<a href=\"https://e.com\">a</a>", "[a](https://e.com)"),
            (
                "<a href=\"https://e.com/a b\">a</a>",
                "[a](<https://e.com/a b>)",
            ),
            (
                "<a href=\"https://e.com/(x)\">a</a>",
                "[a](<https://e.com/(x)>)",
            ),
            (
                "<a href=\"https://e.com\"><b>a</b> b</a>",
                "[**a** b](https://e.com)",
            ),
            (
                "<b>see <a href=\"https://e.com\">this</a> now</b>",
                "**see [this](https://e.com) now**",
            ),
            (
                "<b>see <a href=\"https://e.com\">this</b> now</a>",
                "**see** [**this** now](https://e.com)",
            ),
            (
                "<a href=\"https://e.com\">[1] a]</a>",
                "[\\[1\\] a\\]](https://e.com)",
            ),
            ("<a href=\"javascript:alert(1)\">a</a>", "a"),
            ("<a href=\"#top\">a</a>", "a"),
            ("<a name=\"here\">a</a>", "a"),
            ("<a href=\"https://e.com\"> </a>b", "b"),
            (
                "<a href=\"https://e.com\"><img src=\"https://e.com/p.png\" alt=\"p\"></a>",
                "[![p](https://e.com/p.png)](https://e.com)",
            ),
            ("!<a href=\"https://e.com\">a</a>", "\\![a](https://e.com)"),
            (
                "<a href=\"mailto:a@e.com\">mail</a>",
                "[mail](mailto:a@e.com)",
            ),
        ] {
            let pasted = markdown(&format!("<p>{html}</p>"));
            assert_eq!(pasted, expected, "{html}");
        }
    }

    #[test]
    fn only_pictures_on_the_web_are_kept() {
        let html = "<p><img src=\"https://e.com/a.png\" alt=\"web\"> \
            <img src=\"data:image/png;base64,AAAA\" alt=\"data\"> \
            <img src=\"file:///Users/a/b.png\"> \
            <img src=\"cid:part1\" alt=\"mail\"> \
            <img src=\"data:x\" data-src=\"http://e.com/late.png\" alt=\"late\"></p>";
        let pasted = paste_from_html(html, "", "");
        assert_eq!(
            pasted,
            FromHtml {
                text: "![web](https://e.com/a.png) data mail ![late](http://e.com/late.png)".into(),
                pictures_left_out: 3,
                fallback: None,
            }
        );
    }

    #[test]
    fn a_picture_keeps_no_control_characters_in_its_address() {
        let html = "<p>a <img src=\" https://e.com/a\nb\t.png\r\n# Title\u{7}\" alt=\"x\"> b</p>";
        assert_eq!(markdown(html), "a ![x](<https://e.com/ab.png# Title>) b");
        let late = "<img src=\"data:x\" data-src=\"\nhttps://e.com/a.png\n\" alt=\"x\">";
        assert_eq!(markdown(late), "![x](https://e.com/a.png)");
    }

    #[test]
    fn a_picture_alone_leaves_the_plain_text() {
        let html = "<img src=\"data:image/png;base64,AAAA\">";
        let pasted = paste_from_html(html, "", "");
        assert_eq!(
            pasted,
            FromHtml {
                text: String::new(),
                pictures_left_out: 1,
                fallback: None,
            }
        );
    }

    #[test]
    fn spaces_are_what_a_browser_shows() {
        for (html, expected) in [
            ("<p>  a \n b  </p>", "a b"),
            ("<p>a&nbsp;&nbsp; b</p>", "a b"),
            ("<p>10&nbsp;km</p>", "10 km"),
            ("<p>a<br>b</p>", "a\nb"),
            ("<p>a <br> b</p>", "a\nb"),
            ("<p><br>a<br></p>", "a"),
            ("<p>a<br><br>b</p>", "a\n\nb"),
            ("<p>a<br><br><br>b</p>", "a\n\nb"),
            ("<p>a</p><p>&nbsp;</p><p></p><br><p>b</p>", "a\n\nb"),
            ("<div>a</div><div><br></div><div>b</div>", "a\n\nb"),
            ("<p>全角　スペース</p>", "全角　スペース"),
            ("a<p>b</p>c", "a\n\nb\n\nc"),
            ("<span>a</span> <span>b</span>", "a b"),
            ("<span> a </span>", " a "),
            ("<span>&nbsp;a</span><p>b</p>", " a\n\nb"),
            ("<p>a</p><span>b </span>", "a\n\nb "),
            ("\n<p> a </p>\n", "a"),
            ("<b> a</b>", " **a**"),
            ("<span> a</span><ul><li>b</li></ul>", " a\n\n- b"),
        ] {
            assert_eq!(markdown(html), expected, "{html}");
        }
    }

    #[test]
    fn blocks_become_markdown_blocks() {
        for (html, expected) in [
            ("<h1>a</h1><h6>b</h6>", "# a\n\n###### b"),
            ("<h2>a<br>b</h2>", "## a b"),
            ("<ul><li>a</li><li>b</li></ul>", "- a\n- b"),
            ("<ol start=\"4\"><li>a</li><li>b</li></ol>", "4. a\n5. b"),
            (
                "<ol><li>a<ol start=3><li>b</li></ol></li></ol>",
                "1. a\n\n   3. b",
            ),
            (
                "<ul><li><p>a</p><p>b</p></li><li>c</li></ul>",
                "- a\n\n  b\n\n- c",
            ),
            ("<ul><li>a<br>b</li></ul>", "- a\n  b"),
            ("<ul><li></li><li>b</li></ul>", "-\n- b"),
            ("<ul><ul><li>a</li></ul></ul>", "- - a"),
            (
                "<ul><li><input type=checkbox checked> a</li></ul>",
                "- [x] a",
            ),
            ("<ul><li><input type=checkbox>a</li></ul>", "- [ ] a"),
            ("<li>stray</li>", "stray"),
            (
                "<blockquote><p>a</p><blockquote>b</blockquote></blockquote>",
                "> a\n>\n> > b",
            ),
            ("<blockquote><ul><li>a</li></ul></blockquote>", "> - a"),
            ("<pre>a\n  b\n</pre>", "```\na\n  b\n```"),
            (
                "<pre><code class=\"lang-py\">x = 1</code></pre>",
                "```py\nx = 1\n```",
            ),
            ("<pre>a<br>b</pre>", "```\na\nb\n```"),
            ("<ul><li><pre>x</pre></li></ul>", "- ```\n  x\n  ```"),
            ("<p>a</p><hr><p>b</p>", "a\n\n***\n\nb"),
            ("<table><tr><td>a</td></tr></table>", "a"),
            (
                "<table><tr><td>a</td><td>b</td></tr><tr><td>c</td></tr></table>",
                "| a | b |\n| --- | --- |\n| c |  |",
            ),
            (
                "<table><tr><td>a|b</td><td><code>c|d</code></td></tr></table>",
                "| a\\|b | `c\\|d` |\n| --- | --- |",
            ),
            (
                "<table><tr><td><p>a</p><ul><li>b</li></ul></td><td>c</td></tr></table>",
                "| a b | c |\n| --- | --- |",
            ),
            (
                "<table><tr><td><table><tr><td>a</td><td>b</td></tr></table></td><td>c</td></tr></table>",
                "| a b | c |\n| --- | --- |",
            ),
            ("<dl><dt>term</dt><dd>meaning</dd></dl>", "term\n\nmeaning"),
            (
                "<p>a</p><script>alert(1)</script><style>p{}</style><p>b</p>",
                "a\n\nb",
            ),
            ("<p style=\"display:none\">a</p><p>b</p>", "b"),
            ("<p>a<!-- note -->b</p>", "ab"),
            ("<svg><text>drawn</text></svg>x", "x"),
        ] {
            assert_eq!(markdown(html), expected, "{html}");
        }
    }

    #[test]
    fn notes_get_labels_the_draft_doesnt_have() {
        let html = "<p>a<sup id=\"r1\"><a href=\"#n1\">1</a></sup> \
            b<sup id=\"r2\"><a href=\"#n2\">2</a></sup> \
            c<sup id=\"r3\"><a href=\"#n1\">1</a></sup></p>\
            <ol><li id=\"n1\">one <a href=\"#r1\">↩</a> <a href=\"#r3\">↩</a></li>\
            <li id=\"n2\"><p>two</p><p>more</p><a href=\"#r2\">↩</a></li></ol>";
        let pasted = paste_from_html(html, "", "a[^1] b[^3]");
        assert_eq!(
            pasted.text,
            "a[^2] b[^4] c[^2]\n\n[^2]: one\n\n[^4]: two\n\n    more"
        );
    }

    #[test]
    fn many_notes_get_labels_in_one_pass_over_the_section() {
        let references: String = (0..1_500)
            .map(|number| format!("<a id=r{number} href=#n{number}>{number}</a> "))
            .collect();
        let notes: String = (0..1_500)
            .map(|number| format!("<li id=n{number}>n <a href=#r{number}>^</a></li>"))
            .collect();
        let html = format!("<p>{references}</p><ol>{notes}</ol>");
        let section = format!("{}[^2] [^5]", "word ".repeat(20_000));
        let pasted = paste_from_html(&html, "plain", &section).text;
        let labels: Vec<&str> = pasted
            .split("[^")
            .skip(1)
            .filter_map(|after| after.split_once("]:"))
            .map(|(label, _)| label)
            .collect();
        let expected: Vec<String> = (1..=1_502)
            .filter(|number| ![2, 5].contains(number))
            .map(|number| number.to_string())
            .collect();
        assert_eq!(labels, expected);
    }

    #[test]
    fn links_within_a_page_are_footnotes_only_when_they_look_like_ones() {
        let contents = "<ul><li><a id=\"t1\" href=\"#s1\">Intro</a></li><li><a id=\"t2\" \
            href=\"#s2\">More</a></li></ul><section><h2 id=\"s1\">Intro</h2><p>Body one.</p>\
            <p><a href=\"#t1\">Back to contents</a></p></section><section><h2 id=\"s2\">More</h2>\
            <p>Body two.</p><p><a href=\"#t2\">Back</a></p></section>";
        let top = "<p><a name=\"top\"></a>Start <a href=\"#end\">jump to end</a></p>\
            <p>middle</p><p id=\"end\">End. <a href=\"#top\">top</a></p>";
        for html in [contents, top] {
            let pasted = markdown(html);
            assert!(!pasted.contains("[^"), "{pasted}");
        }
        assert_eq!(
            markdown(
                "<p>a<a id=r href=#n>†</a></p><p>b<sup><a id=s href=#m>note</a></sup></p>\
                <p id=n>dagger <a href=#r>^</a></p><p id=m>long <a href=#s>^</a></p>"
            ),
            "a[^1]\n\nb[^2]\n\n[^1]: dagger\n\n[^2]: long"
        );
    }

    /// The formatting that some markdown shows, as HTML.
    fn shown(markdown: &str) -> String {
        let mut html = String::new();
        for event in Parser::new_ext(markdown, markdown::options()) {
            match event {
                Event::Text(text) => html.push_str(&text),
                Event::SoftBreak | Event::HardBreak => html.push_str("<br>"),
                Event::Start(Tag::Paragraph) | Event::End(TagEnd::Paragraph) => {}
                Event::Start(Tag::Strong) => html.push_str("<b>"),
                Event::End(TagEnd::Strong) => html.push_str("</b>"),
                Event::Start(Tag::Emphasis) => html.push_str("<i>"),
                Event::End(TagEnd::Emphasis) => html.push_str("</i>"),
                Event::Start(Tag::Strikethrough) => html.push_str("<s>"),
                Event::End(TagEnd::Strikethrough) => html.push_str("</s>"),
                other => html.push_str(&format!("{other:?}")),
            }
        }
        html
    }

    #[test]
    fn formatted_symbols_stay_symbols() {
        for html in [
            "<b>*</b>",
            "<b>_</b>",
            "<i>*</i>",
            "<i>_</i>",
            "<s>~</s>",
            "<b>~</b>",
            "<b>**</b>",
            "a <b>*</b> b",
            "<b>-</b>",
            "<i>-</i>",
            "<b>* *</b>",
            "x<br><b>*</b>",
            "<b>a*</b>",
            "<b>_a_</b>",
            "<i>a</i>*",
            "<b>a</b>**",
            "<s>~~</s>",
            "<i>*a*</i>",
        ] {
            let pasted = markdown(&format!("<p>{html}</p>"));
            assert_eq!(shown(&pasted), html, "{pasted}");
        }
        assert_eq!(shown(&markdown("<p>snake<b>_</b>case</p>")), "snake_case");
    }

    #[test]
    fn pipes_never_make_a_table() {
        for (html, visible) in [
            ("<p>|a|b|<br>|-|-|</p>", "|a|b|\n|-|-|"),
            ("<p>a | b<br>-|-</p>", "a | b\n-|-"),
            ("<p>Name | Age<br>:--- | ---</p>", "Name | Age\n:--- | ---"),
            ("<p>a|b<br>:-:|:-:</p>", "a|b\n:-:|:-:"),
            ("<h2>a | b</h2><p>-|-</p>", "a | b-|-"),
        ] {
            let pasted = markdown(html);
            assert!(!shown(&pasted).contains("Table"), "{pasted}");
            assert_eq!(read(&pasted).0, visible, "{pasted}");
        }
    }

    /// How much work a paste of some HTML takes, in nodes, bytes of attributes and steps.
    fn work(html: &str) -> usize {
        let work = Rc::default();
        let _fallback = convert(html, &work).err();
        work.get()
    }

    #[test]
    fn small_html_cant_make_a_huge_tree() {
        let open: String = (0..250).map(|number| format!("<b id={number}>")).collect();
        let html = format!("<p>{open}</p>{}", "<p>x</p>".repeat(2_000));
        assert_eq!(paste_from_html(&html, "plain", "").text, "plain");
        let element = NODE_WORK + ATTRIBUTE_WORK + 10;
        assert!(work(&html) <= most_work(&html) + element);
    }

    #[test]
    fn work_grows_with_the_html_and_no_faster() {
        let rules = ".a{font-weight:bold}".repeat(1_500);
        let pages = [
            "<hr>".repeat(8_000),
            format!("<table>{}", "<i>a</i>".repeat(4_000)),
            format!("<style>{rules}</style>{}", "<i class=a>x</i>".repeat(1_000)),
            format!("{}{}", "<div>".repeat(255), "<p>x".repeat(8_000)),
            format!(
                "{}{}",
                "<ul><li><blockquote>".repeat(85),
                "x<br>".repeat(8_000)
            ),
        ];
        for html in pages {
            let work = work(&html);
            assert!(work <= 64 * html.len(), "{} bytes took {work}", html.len());
        }
        let bold = markdown(&format!(
            "<style>{rules}</style>{}",
            "<i class=a>x</i>".repeat(2)
        ));
        assert_eq!(bold, "***xx***");
    }

    #[test]
    fn a_reference_without_its_note_is_text() {
        let html = "<p>a<sup id=\"r1\"><a href=\"#n1\">[1]</a></sup></p>";
        assert_eq!(markdown(html), "a\\[1]");
    }

    #[test]
    fn word_lists_nest_by_level() {
        let item = |level: usize, list: usize, marker: &str, text: &str| {
            format!(
                "<p style='mso-list:l{list} level{level} lfo{list}'><![if !supportLists]>\
                 <span style='mso-list:Ignore'>{marker}<span>&nbsp;&nbsp;</span></span>\
                 <![endif]>{text}</p>"
            )
        };
        let html = [
            item(1, 0, "1.", "a"),
            item(2, 0, "a.", "b"),
            item(3, 0, "i.", "c"),
            item(1, 0, "2.", "d"),
            "<p>between</p>".into(),
            item(1, 1, "·", "e"),
            item(1, 2, "§", "f"),
            item(1, 3, "3)", "g"),
        ]
        .concat();
        assert_eq!(
            markdown(&html),
            "1. a\n   1. b\n      1. c\n2. d\n\nbetween\n\n- e\n\n* f\n\n3. g"
        );
    }

    #[test]
    fn the_plain_text_comes_from_a_code_editor() {
        let source = "# Title\n\nSome *words*.";
        let vs_code = "<meta charset='utf-8'><div style=\"color: #d4d4d4;font-family: Menlo, \
            monospace;white-space: pre;\"><div><span style=\"color: #569cd6;\"># Title</span></div>\
            <br><div><span>Some *words*.</span></div></div>";
        assert_eq!(paste_from_html(vs_code, source, "").text, source);
        let monospace = "<div style=\"font-family: 'SF Mono', monospace\"><div><span \
            style=\"color:red\"># Title</span></div><div>Some *words*.</div></div>";
        assert_eq!(paste_from_html(monospace, source, "").text, source);
        let colored = "<div><span style=\"color:red\"># Title</span></div><div>Some *words*.</div>";
        assert_eq!(
            paste_from_html(colored, source, "").text,
            "\\# Title\n\nSome \\*words\\*."
        );
        let inner = "<p>Use <span style=\"font-family: Courier\">*args</span> here</p>";
        assert_eq!(
            paste_from_html(inner, "Use *args here", "").text,
            "Use \\*args here"
        );
        let plain = "<p>One</p><p>Two</p>";
        assert_eq!(paste_from_html(plain, "One\nTwo", "").text, "One\n\nTwo");
        assert_eq!(paste_from_html("", "plain", "").text, "plain");
    }

    #[test]
    fn plain_text_that_looks_like_markdown_still_takes_the_formatting() {
        let word_break = "<p class=MsoNormal>Night fell.</p><p class=MsoNormal align=center \
            style='text-align:center'>#</p><p class=MsoNormal>Morning came.</p>";
        let pasted = paste_from_html(word_break, "Night fell.\n#\nMorning came.", "").text;
        assert_eq!(pasted, "Night fell.\n\n\\#\n\nMorning came.");
        let dashes = "<p>Chapter one</p><p>---</p>";
        let pasted = paste_from_html(dashes, "Chapter one\n---", "").text;
        assert_eq!(read(&pasted), ("Chapter one---".into(), false), "{pasted}");
        let docs = "<meta charset=\"utf-8\"><b style=\"font-weight:normal;\" \
            id=\"docs-internal-guid-1\"><p dir=\"ltr\"><span>She said *no* twice.</span></p>\
            <p dir=\"ltr\"><span>Then left.</span></p></b>";
        let pasted = paste_from_html(docs, "She said *no* twice.\nThen left.", "").text;
        assert_eq!(pasted, "She said \\*no\\* twice.\n\nThen left.");
        let tag = "<p>Use &lt;b&gt; for bold</p>";
        let pasted = paste_from_html(tag, "Use <b> for bold", "").text;
        assert_eq!(
            read(&pasted),
            ("Use <b> for bold".into(), false),
            "{pasted}"
        );
        let link = "<div>[link](http://x)</div>";
        let pasted = paste_from_html(link, "[link](http://x)", "").text;
        assert_eq!(
            read(&pasted),
            ("[link](http://x)".into(), false),
            "{pasted}"
        );
    }

    #[test]
    fn nesting_has_a_limit() {
        let depth = DEEPEST_HTML - 1;
        let lists = format!(
            "{}x{}",
            "<ul><li>".repeat(depth),
            "</li></ul>".repeat(depth)
        );
        let pasted = markdown(&lists);
        let widest = pasted.lines().map(str::len).max().unwrap();
        assert!(widest <= 2 * DEEPEST_NESTING + 3, "{pasted}");
        let quotes = format!(
            "{}x{}",
            "<blockquote>".repeat(depth),
            "</blockquote>".repeat(depth)
        );
        assert_eq!(
            markdown(&quotes),
            format!("{}x", "> ".repeat(DEEPEST_NESTING))
        );
        let divs = format!("{}x", "<div><span>".repeat(DEEPEST_HTML / 2));
        assert_eq!(markdown(&divs), "x");
        let too_deep = format!("{}x", "<div>".repeat(DEEPEST_HTML + 1));
        assert_eq!(paste_from_html(&too_deep, "plain", "").text, "plain");
        let items = format!("<ul>{}</ul>", "<li>x".repeat(10_000));
        assert_eq!(markdown(&items).lines().count(), 10_000);
        let tables = "<table><tr><td colspan=100000>a</td><td>b</td></tr></table>".repeat(10);
        let widest = markdown(&tables).lines().map(str::len).max().unwrap();
        assert!(widest <= 6 * MOST_COLUMNS + 10);
    }

    #[test]
    fn the_deepest_html_fits_on_a_small_stack() {
        let depth = DEEPEST_HTML;
        let pages = [
            format!("{}x", "<ul><li>".repeat(depth)),
            format!("{}x", "<blockquote>".repeat(depth)),
            format!("{}x", "<table><tr><td>".repeat(depth)),
            format!(
                "{}x",
                "<ol><li><table><tr><td><blockquote><p><b><a href=\"https://e.com\">"
                    .repeat(depth / 5)
            ),
            format!("{}x", "<div><span><i>".repeat(depth / 3)),
        ];
        // The Mac runs background work on threads with stacks this small.
        let thread = std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(move || {
                for page in pages {
                    assert!(markdown(&page).contains('x'));
                }
            });
        thread.unwrap().join().unwrap();
    }

    /// Tags that html5ever nests deeper each time they come, though some have end tags or are
    /// ones that a browser closes by itself.
    const NESTS_WITHOUT_END: [&str; 11] = [
        "<ul></span>",
        "<ol></b>",
        "<blockquote></i>",
        "<div></q>",
        "<table><tr><td></span>",
        "<template></span>",
        "<b><i><div></b>",
        "<li><dd>",
        "<optgroup>",
        "<rb>",
        "<math><mi><p>",
    ];

    #[test]
    fn html_that_nests_without_end_is_pasted_as_plain_text_on_a_small_stack() {
        let thread = std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(|| {
                for tags in NESTS_WITHOUT_END {
                    for count in [300, 4_000, 100_000] {
                        let html = format!("{}x", tags.repeat(count));
                        let pasted = paste_from_html(&html, "plain", "");
                        assert_eq!(pasted.text, "plain", "{count} of {tags}");
                    }
                }
            });
        thread.unwrap().join().unwrap();
    }

    #[test]
    fn html_that_nests_without_end_stops_being_read_early() {
        for tags in NESTS_WITHOUT_END {
            let html = tags.repeat((1 << 20) / tags.len());
            let work = work(&html);
            let most = (DEEPEST_HTML * 5 + CHUNK) * NODE_WORK;
            assert!(work <= most, "{tags} took {work}");
        }
    }

    #[test]
    fn a_paste_of_the_plain_text_says_why() {
        let open: String = (0..250).map(|number| format!("<b id={number}>")).collect();
        let pages = [
            ("a".repeat(LONGEST_HTML + 1), Some(Fallback::TooLong)),
            ("<div>".repeat(DEEPEST_HTML + 1), Some(Fallback::TooDeep)),
            (
                format!("<p>{open}</p>{}", "<p>x</p>".repeat(2_000)),
                Some(Fallback::TooMuchWork),
            ),
            ("<p>x</p>".into(), None),
            (String::new(), None),
        ];
        for (html, fallback) in pages {
            let pasted = paste_from_html(&html, "plain", "");
            assert_eq!(pasted.fallback, fallback, "{} bytes", html.len());
            assert_eq!(pasted.text == "plain", html != "<p>x</p>");
        }
        let read = || -> Result<(), Fallback> { panic!("a parser that can't read this") };
        assert_eq!(without_panic(read), Err(Fallback::Unreadable));
    }

    /// The fixtures with some bytes changed, cut out or repeated, and random tags in them.
    fn mutated(html: &str, random: &mut fastrand::Rng) -> String {
        const TAGS: [&str; 16] = [
            "<b>",
            "</b>",
            "<ul>",
            "<li>",
            "</ul>",
            "<table>",
            "<td>",
            "<tr>",
            "</table>",
            "<pre>",
            "<a href=\"#x\" id=\"y\">",
            "<p id=\"x\">",
            "<sup>",
            "</p>",
            "<br>",
            "<hr>",
        ];
        let mut bytes = html.as_bytes().to_vec();
        for _ in 0..random.usize(1..20) {
            if bytes.is_empty() {
                break;
            }
            let place = random.usize(..bytes.len());
            match random.u8(..4) {
                0 => bytes[place] = random.u8(..),
                1 => {
                    let end = (place + random.usize(..200)).min(bytes.len());
                    bytes.drain(place..end);
                }
                2 => {
                    let end = (place + random.usize(..200)).min(bytes.len());
                    let repeated = bytes[place..end].repeat(random.usize(1..5));
                    bytes.splice(place..place, repeated);
                }
                _ => {
                    let tag = TAGS[random.usize(..TAGS.len())];
                    bytes.splice(place..place, tag.bytes());
                }
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[test]
    fn any_html_gives_some_markdown_with_work_in_proportion() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/html");
        let mut fixtures: Vec<String> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "html")
            })
            .map(|path| fs::read_to_string(path).unwrap())
            .collect();
        fixtures.sort();
        let mut random = fastrand::Rng::with_seed(7);
        for round in 0..3_000 {
            let html = if round % 3 == 0 {
                let bytes: Vec<u8> = (0..random.usize(..2_000)).map(|_| random.u8(..)).collect();
                String::from_utf8_lossy(&bytes).into_owned()
            } else {
                mutated(&fixtures[round % fixtures.len()], &mut random)
            };
            let pasted = paste_from_html(&html, "plain", "[^1]");
            let work = work(&html);
            assert!(
                work <= 64 * html.len() + FEWEST_MOST_WORK,
                "round {round} took {work} for {} bytes",
                html.len()
            );
            assert!(
                pasted.text.len() <= 64 * html.len() + 1_000,
                "round {round} gave {} bytes from {}",
                pasted.text.len(),
                html.len()
            );
        }
    }
}
