//! The layout Nitium writes its list-shaped `.tmt` files in (workspaces, `bookmarks.tmt`):
//!
//! ```text
//! ::kind(nitium.workspace, version: "0.1.0")
//! ::meta(name: "Dev")
//!
//! @bookmark[Rust]("https://www.rust-lang.org/")
//! @bookmark("https://example.com/")
//!
//! =[Folder]
//!
//! @bookmark[Docs]("https://docs.rs/")
//! ```
//!
//! Header declarations on consecutive lines, a blank line before and after every section
//! heading, no blank lines between the elements of one level, and an element's content (its
//! title) before its arguments, like a Markdown link.

use tomet_ast::{Block, Element, Inline, Paragraph, SoftBreak};

/// The printer configuration for [the layout](self); `content_first` names the elements whose
/// content is written before their arguments (`@bookmark[Title]("url")`).
pub(crate) fn printer_config(content_first: &[&str]) -> tomet_config::PrinterConfig {
    let mut config = tomet_config::PrinterConfig::default();
    let format = &mut config.format;
    format.attribute_blank_between = Some(false);
    format.attribute_blank_after = Some(true);
    format.section_blank_before = Some(true);
    format.section_blank_after = Some(true);
    for name in content_first {
        format.elements.insert(
            (*name).to_string(),
            tomet_config::ElementConfig {
                group_order: Some(tomet_style::GroupOrder::ContentFirst),
                ..Default::default()
            },
        );
    }
    config
}

/// One element per line with no blank lines between them: a single paragraph of inline
/// elements joined by line breaks (`None` when there are no elements).
pub(crate) fn element_lines(elements: impl IntoIterator<Item = Element>) -> Option<Block> {
    let mut lines = Vec::new();
    for mut element in elements {
        element.placement = tomet_ast::Placement::Inline;
        if !lines.is_empty() {
            lines.push(Inline::SoftBreak(SoftBreak {
                span: Default::default(),
            }));
        }
        lines.push(Inline::Element(element));
    }
    (!lines.is_empty()).then(|| Block::Paragraph(Paragraph::new(lines, Default::default())))
}
