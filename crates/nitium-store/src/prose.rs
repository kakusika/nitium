//! Free text a person writes (a page note, an event note) held as Tomet content, so a file
//! writes it as prose (`note: | …`, an element's `| …` run) and not as one escaped string.

use tomet_ast::{Block, Inline, Paragraph, Text};

/// Text as content: read as Tomet prose. Text that is not Tomet (an unclosed `[`) is kept as one
/// paragraph of plain text, which the printer escapes.
pub(crate) fn content_of(text: &str) -> Vec<Block> {
    match tomet_ast_parser::parse_document(text) {
        Ok(doc) if doc.header.is_empty() && !doc.body.is_empty() => doc.body,
        _ => vec![Block::Paragraph(Paragraph::new(
            vec![Inline::Text(Text::new(text, Default::default()))],
            Default::default(),
        ))],
    }
}

/// Content as the text a person edits: the Tomet prose it holds.
pub(crate) fn text_of(content: &[Block]) -> String {
    tomet_printer::content_to_tmt(content, &tomet_config::PrinterConfig::default())
}
