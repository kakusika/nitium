//! Tomet (`.tmt`) AST encoder and parser for workspace files.

use tomet_ast::{
    Attribute, Block, Data, Document, Element, EntryKey, Inline, Member, Name, Paragraph,
    Placement, PlainValue, Section, SoftBreak, Text, Tuple, Value,
};

use nitium_core::input::{is_pinnable_url, without_fragment};

use super::tree::{Workspace, WorkspaceNode};

const WORKSPACE_KIND: &str = "nitium.workspace";
const WORKSPACE_VERSION: &str = "0.1.0";

fn text_val(s: &str) -> Value {
    Value::from(cotomet::Scalar::Text(s.to_string()))
}

/// Encodes a [`Workspace`] as a Tomet (`.tmt`) document via `tomet-ast` and `tomet-printer`,
/// representing folders as native Tomet sections (`= Folder`, `== Subfolder`).
pub fn encode_workspace_tmt(ws: &Workspace) -> String {
    let kind_args = Tuple::try_from_parts(
        [text_val(WORKSPACE_KIND)],
        [(
            EntryKey::Name("version".to_string()),
            Member::Value(text_val(WORKSPACE_VERSION)),
        )],
    )
    .expect("static kind args are unique");
    let kind_decl = Attribute {
        name: Name::bare("kind"),
        args: Some(kind_args),
        content: None,
        id: None,
        span: Default::default(),
    };

    let mut meta_pairs = vec![("name".to_string(), text_val(&ws.name))];
    if let Some(icon) = normalized_optional(ws.icon.as_deref()) {
        meta_pairs.push(("icon".to_string(), text_val(icon)));
    }
    if let Some(color) = normalized_optional(ws.color.as_deref()) {
        meta_pairs.push(("color".to_string(), text_val(color)));
    }
    let meta_decl = Attribute {
        name: Name::bare("meta"),
        args: Some(Tuple::from_named(meta_pairs)),
        content: None,
        id: None,
        span: Default::default(),
    };

    let body = build_blocks(&ws.items, 1);
    let doc = Document::new(vec![kind_decl, meta_decl], body, Default::default());
    tomet_printer::document_to_tmt_with_config(&doc, &workspace_style())
}

/// How workspace files are written: the header declarations on consecutive lines, a blank line
/// before and after every folder heading and none between bookmarks, and each bookmark as
/// `@bookmark[Title]("url", …)` (content first, like a link).
fn workspace_style() -> tomet_config::PrinterConfig {
    let mut config = tomet_config::PrinterConfig::default();
    let format = &mut config.format;
    format.attribute_blank_between = Some(false);
    format.attribute_blank_after = Some(true);
    format.section_blank_before = Some(true);
    format.section_blank_after = Some(true);
    format.elements.insert(
        "bookmark".to_string(),
        tomet_config::ElementConfig {
            group_order: Some(tomet_style::GroupOrder::ContentFirst),
            ..Default::default()
        },
    );
    config
}

fn build_blocks(nodes: &[WorkspaceNode], section_level: usize) -> Vec<Block> {
    // Emit bookmarks before sections at every level so root/folder bookmarks are never
    // accidentally absorbed into a preceding section when re-parsed. A level's bookmarks are
    // one paragraph, one `@bookmark` per line with no blank lines between them; only the
    // section headings are set off by blank lines.
    let mut blocks = Vec::new();
    let mut line_items = Vec::new();
    for node in nodes {
        if let WorkspaceNode::Bookmark {
            url,
            title,
            note,
            icon,
            color,
        } = node
        {
            if !line_items.is_empty() {
                line_items.push(Inline::SoftBreak(SoftBreak {
                    span: Default::default(),
                }));
            }
            line_items.push(Inline::Element(build_bookmark_element(
                url,
                title.as_deref(),
                note.as_deref(),
                icon.as_deref(),
                color.as_deref(),
            )));
        }
    }
    if !line_items.is_empty() {
        blocks.push(Block::Paragraph(Paragraph::new(line_items, Default::default())));
    }
    for node in nodes {
        if let WorkspaceNode::Folder {
            name,
            icon,
            color,
            open,
            children,
        } = node
        {
            let mut sec_pairs = Vec::new();
            if let Some(icon) = normalized_optional(icon.as_deref()) {
                sec_pairs.push(("icon".to_string(), text_val(icon)));
            }
            if let Some(color) = normalized_optional(color.as_deref()) {
                sec_pairs.push(("color".to_string(), text_val(color)));
            }
            if *open {
                sec_pairs.push(("open".to_string(), Value::from(cotomet::Scalar::Bool(true))));
            }
            let mut sec = Section::new(
                section_level,
                vec![Inline::Text(Text::new(name.as_str(), Default::default()))],
                Default::default(),
            );
            if !sec_pairs.is_empty() {
                sec.data.args = Some(Tuple::from_named(sec_pairs));
            }
            sec.blocks = build_blocks(children, section_level + 1);
            blocks.push(Block::Section(sec));
        }
    }
    blocks
}

/// `@bookmark[Title]("url", note: …, icon: …, color: …)`: the title is the element's content
/// (its visible label, like a Markdown link's text), the URL its positional argument.
fn build_bookmark_element(
    url: &str,
    title: Option<&str>,
    note: Option<&str>,
    icon: Option<&str>,
    color: Option<&str>,
) -> Element {
    let mut bindings = Vec::new();
    if let Some(note) = normalized_optional(note) {
        bindings.push((
            EntryKey::Name("note".to_string()),
            Member::Value(text_val(note)),
        ));
    }
    if let Some(icon) = normalized_optional(icon) {
        bindings.push((
            EntryKey::Name("icon".to_string()),
            Member::Value(text_val(icon)),
        ));
    }
    if let Some(color) = normalized_optional(color) {
        bindings.push((
            EntryKey::Name("color".to_string()),
            Member::Value(text_val(color)),
        ));
    }
    let args = Tuple::try_from_parts([text_val(url)], bindings)
        .expect("static bookmark keys are unique");
    let content = normalized_optional(title).map(|title| {
        vec![Block::Paragraph(Paragraph::new(
            vec![Inline::Text(Text::new(title, Default::default()))],
            Default::default(),
        ))]
    });
    Element {
        name: Name::bare("bookmark"),
        placement: Placement::Inline,
        data: Data {
            args: Some(args),
            ..Default::default()
        },
        content,
        id: None,
        connects: Vec::new(),
        span: Default::default(),
    }
}

fn normalized_optional(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

/// Parses a Tomet (`.tmt`) document into a [`Workspace`] with the given `id`.
pub fn parse_workspace_tmt(id: &str, text: &str) -> tomet_ast_parser::Result<Workspace> {
    let doc: Document = tomet_ast_parser::parse_document(text)?;

    let mut name: Option<String> = None;
    let mut icon: Option<String> = None;
    let mut color: Option<String> = None;

    for attr in &doc.header {
        if !attr.name.is_bare_named("meta") {
            continue;
        }
        let Some(args) = &attr.args else {
            continue;
        };
        if let Some(parsed_name) = args.get("name").and_then(value_as_trimmed_string) {
            name = Some(parsed_name);
        }
        if let Some(val) = args.get("icon") {
            icon = value_as_trimmed_string(val);
        }
        if let Some(val) = args.get("color") {
            color = value_as_trimmed_string(val);
        }
    }

    let items = parse_blocks(&doc.body);

    Ok(Workspace {
        id: id.to_string(),
        name: name.unwrap_or_else(|| id.to_string()),
        icon,
        color,
        items,
    })
}

fn parse_blocks(blocks: &[Block]) -> Vec<WorkspaceNode> {
    let mut nodes = Vec::new();
    for block in blocks {
        match block {
            Block::Element(el) => {
                if let Some(node) = parse_element(el) {
                    nodes.push(node);
                }
            }
            Block::Section(sec) => {
                let raw_title = section_title_text(&sec.title);
                let name = if raw_title.is_empty() {
                    "Folder".to_string()
                } else {
                    raw_title
                };
                let (icon, color) = parse_icon_color(sec.data.args.as_ref());
                let open = sec
                    .data
                    .args
                    .as_ref()
                    .and_then(|args| args.get("open"))
                    .and_then(|val| val.to_plain().ok())
                    .is_some_and(|val| matches!(val, PlainValue::Bool(true)));
                let children = parse_blocks(&sec.blocks);
                nodes.push(WorkspaceNode::Folder {
                    name,
                    icon,
                    color,
                    open,
                    children,
                });
            }
            Block::Paragraph(p) => {
                for inline in &p.content {
                    if let Inline::Element(el) = inline
                        && let Some(node) = parse_element(el)
                    {
                        nodes.push(node);
                    }
                }
            }
            _ => {}
        }
    }
    nodes
}

/// The plain text of an element's content (paragraphs joined by a space).
fn blocks_plain_text(blocks: &[Block]) -> String {
    let parts: Vec<String> = blocks
        .iter()
        .filter_map(|block| match block {
            Block::Paragraph(p) => Some(section_title_text(&p.content)),
            _ => None,
        })
        .filter(|t| !t.is_empty())
        .collect();
    parts.join(" ")
}

fn section_title_text(inlines: &[Inline]) -> String {
    let mut out = String::new();
    for inline in inlines {
        match inline {
            Inline::Text(t) => out.push_str(&t.value),
            Inline::SoftBreak(_) => out.push(' '),
            _ => {}
        }
    }
    out.trim().to_string()
}

fn parse_element(el: &Element) -> Option<WorkspaceNode> {
    let args = el.data.args.as_ref();
    if el.name.is_bare_named("bookmark") {
        let raw_url = args.and_then(|t| positional_string(t, 0))?;
        let url = without_fragment(&raw_url);
        if !is_pinnable_url(url) {
            return None;
        }
        // The title is the element's content (`@bookmark[Title](…)`); older files kept it in
        // a `title:` argument.
        let title = el
            .content
            .as_deref()
            .map(blocks_plain_text)
            .filter(|t| !t.is_empty())
            .or_else(|| {
                args.and_then(|t| t.get("title"))
                    .and_then(value_as_trimmed_string)
            });
        let note = args
            .and_then(|t| t.get("note"))
            .and_then(value_as_trimmed_string);
        let (icon, color) = parse_icon_color(args);
        Some(WorkspaceNode::Bookmark {
            url: url.to_string(),
            title,
            note,
            icon,
            color,
        })
    } else {
        None
    }
}

fn parse_icon_color(args: Option<&Tuple>) -> (Option<String>, Option<String>) {
    let Some(args) = args else {
        return (None, None);
    };
    let icon = args.get("icon").and_then(value_as_trimmed_string);
    let color = args.get("color").and_then(value_as_trimmed_string);
    (icon, color)
}

fn positional_string(args: &Tuple, index: usize) -> Option<String> {
    args.nth_unnamed(index)
        .or_else(|| args.get(&index.to_string()))
        .and_then(value_as_trimmed_string)
}

fn value_as_trimmed_string(val: &Value) -> Option<String> {
    let PlainValue::Text(s) = val.to_plain().ok()? else {
        return None;
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}
