//! A file of events, `::kind(nitium.day)`: one day (`2026-12-18.tmt`) or the recurring events
//! (`recurring.tmt`).
//!
//! ```text
//! ::kind(nitium.day, version: "0.1.0")
//! ::meta(date: 2026-12-18)
//!
//! @event(07:00, title: 起床, alarm: 0m)#(20261218-070000-a3f1)
//! | 7:40 の電車に乗る。
//!
//! @event(13:00, until: 14:30, title: 打ち合わせ, alarm: 10m)#(20261218-070100-b001)
//!
//! @skip(20261201-090000-c002)
//!
//! A daily note: anything else in the file is the person's and is kept as written.
//! ```
//!
//! The file is held as its text and edited in place: an edit replaces, adds or removes the text
//! of one `@event` or `@skip` and leaves every other byte as the person wrote it, so their
//! prose keeps its own spelling (`**bold**` stays `**bold**`). New events go in order of time,
//! before the skips, and the skips before the rest.

use nitium_schedule::{Date, Day, DayPlan, Event, Lead, Recurring, TimeOfDay, Weekdays};
use tomet_ast::{
    Attribute, Block, Data, Document, Element, EntryKey, Id, Member, Name, Placement, PlainValue,
    Tuple, Value,
};

const KIND: &str = "nitium.day";
const VERSION: &str = "0.1.0";
const EVENT: &str = "event";
const SKIP: &str = "skip";

/// A file of events: its text, the document read from it, and the date it is for (`None` for
/// `recurring.tmt`).
#[derive(Debug, Clone)]
pub struct EventFile {
    date: Option<Date>,
    source: String,
    doc: Document,
}

impl EventFile {
    /// A new, empty day: the `::kind` and `::meta(date: …)` header and nothing else.
    pub fn new_day(date: Date) -> Self {
        Self::fresh(Some(date))
    }

    /// A new, empty `recurring.tmt`.
    pub fn new_recurring() -> Self {
        Self::fresh(None)
    }

    fn fresh(date: Option<Date>) -> Self {
        let kind = Attribute {
            name: Name::bare("kind"),
            args: Some(
                Tuple::try_from_parts(
                    [text(KIND)],
                    [(
                        EntryKey::Name("version".to_string()),
                        Member::Value(text(VERSION)),
                    )],
                )
                .expect("static kind args are unique"),
            ),
            content: None,
            id: None,
            span: Default::default(),
        };
        let mut header = vec![kind];
        if let Some(date) = date {
            header.push(Attribute {
                name: Name::bare("meta"),
                args: Some(Tuple::from_named([(
                    "date".to_string(),
                    text(&date.to_string()),
                )])),
                content: None,
                id: None,
                span: Default::default(),
            });
        }
        let header = Document::new(header, Vec::new(), Default::default());
        let source = tomet_printer::document_to_tmt_with_config(&header, &printer_config());
        Self::parse(date, &source).expect("a printed header reads back")
    }

    /// Reads a file for `date` (`None`: `recurring.tmt`).
    pub fn parse(date: Option<Date>, text: &str) -> tomet_ast_parser::Result<Self> {
        Ok(Self {
            date,
            source: text.to_string(),
            doc: tomet_ast_parser::parse_document(text)?,
        })
    }

    /// Whether the file says nothing: no event, skip, note or anything else after its header.
    pub fn is_empty(&self) -> bool {
        self.doc.body.is_empty()
    }

    /// The day's plan: its events and skips (`None` for `recurring.tmt`, which is no day).
    pub fn plan(&self) -> Option<DayPlan> {
        let mut plan = DayPlan::new(self.date?);
        let mut unnamed = Vec::new();
        for element in self.elements() {
            if element.name.is_bare_named(EVENT) {
                if let Some((event, _)) = read_event(element, &mut unnamed) {
                    plan.events.push(event);
                }
            } else if element.name.is_bare_named(SKIP)
                && let Some(id) = first_arg(element, "id")
            {
                plan.skips.push(id);
            }
        }
        Some(plan)
    }

    /// The recurring events: every `@event` with a `repeat:` of at least one day.
    pub fn recurring(&self) -> Vec<Recurring> {
        let mut unnamed = Vec::new();
        self.elements()
            .filter(|element| element.name.is_bare_named(EVENT))
            .filter_map(|element| read_event(element, &mut unnamed))
            .filter_map(|(event, repeat)| {
                (!repeat.is_empty()).then_some(Recurring { event, repeat })
            })
            .collect()
    }

    /// Writes `event` (with `repeat`, in `recurring.tmt`), replacing the event with its id, at
    /// its place in time order.
    pub fn put_event(&mut self, event: &Event, repeat: Weekdays) {
        self.remove_event(&event.id);
        let index = self
            .doc
            .body
            .iter()
            .position(|block| match block {
                Block::Element(el) if el.name.is_bare_named(EVENT) => {
                    event_time(el).is_some_and(|at| at > event.at)
                }
                Block::Element(el) => !el.name.is_bare_named(EVENT),
                _ => true,
            })
            .unwrap_or(self.doc.body.len());
        self.insert_block(index, &event_element(event, repeat));
    }

    /// Removes the event `id`; `false` when there is none.
    pub fn remove_event(&mut self, id: &str) -> bool {
        let mut unnamed = Vec::new();
        let index = self.doc.body.iter().position(|block| match block {
            Block::Element(el) if el.name.is_bare_named(EVENT) => {
                read_event(el, &mut unnamed).is_some_and(|(event, _)| event.id == id)
            }
            _ => false,
        });
        match index {
            Some(index) => {
                self.remove_block(index);
                true
            }
            None => false,
        }
    }

    /// Skips the recurring event `id` on this day (`skip: true`) or stops skipping it.
    pub fn set_skip(&mut self, id: &str, skip: bool) {
        let is_this_skip = |block: &Block| match block {
            Block::Element(el) => {
                el.name.is_bare_named(SKIP) && first_arg(el, "id").as_deref() == Some(id)
            }
            _ => false,
        };
        if !skip {
            while let Some(index) = self.doc.body.iter().position(is_this_skip) {
                self.remove_block(index);
            }
            return;
        }
        if self.doc.body.iter().any(is_this_skip) {
            return;
        }
        let index = self
            .doc
            .body
            .iter()
            .position(|block| {
                !matches!(block, Block::Element(el)
                    if el.name.is_bare_named(EVENT) || el.name.is_bare_named(SKIP))
            })
            .unwrap_or(self.doc.body.len());
        self.insert_block(index, &skip_element(id));
    }

    /// The file's text.
    pub fn to_tmt(&self) -> String {
        self.source.clone()
    }

    /// Writes `element` as the block at `index`: before the block there now, with a blank line
    /// after it, or after the last block, with a blank line before it.
    fn insert_block(&mut self, index: usize, element: &Element) {
        let text = element_text(element);
        match self.doc.body.get(index) {
            Some(next) => {
                let at = next.span().start;
                self.source.insert_str(at, &format!("{text}\n\n"));
            }
            None => {
                let kept = self.source.trim_end().len();
                self.source.truncate(kept);
                self.source.push_str(if kept == 0 { "" } else { "\n\n" });
                self.source.push_str(&text);
                self.source.push('\n');
            }
        }
        self.reread();
    }

    /// Takes the block at `index` out with the blank lines after it, so the next block stands
    /// where it stood; the last block takes the blank lines before it instead.
    fn remove_block(&mut self, index: usize) {
        let span = self.doc.body[index].span();
        let rest = &self.source[span.end..];
        let after = rest.len() - rest.trim_start().len();
        if span.end + after == self.source.len() {
            let kept = self.source[..span.start].trim_end().len();
            self.source.truncate(kept);
            if kept > 0 {
                self.source.push('\n');
            }
        } else {
            self.source.replace_range(span.start..span.end + after, "");
        }
        self.reread();
    }

    /// Reads the document again after its text changed, so the spans are the text's.
    fn reread(&mut self) {
        self.doc = tomet_ast_parser::parse_document(&self.source)
            .expect("an edit of a readable file stays readable");
    }

    /// The elements standing on their own in the body, in order.
    fn elements(&self) -> impl Iterator<Item = &Element> {
        self.doc.body.iter().filter_map(|block| match block {
            Block::Element(el) => Some(el),
            _ => None,
        })
    }
}

/// The id an event written without one goes by: `_0700`, then `_0700-2` for a second one at
/// the same time. It is stable while the file is not edited by hand, which is all a snooze
/// needs; Nitium never writes it, and gives the event an id of its own when it saves it.
fn synthetic_id(at: TimeOfDay, unnamed: &mut Vec<TimeOfDay>) -> String {
    let nth = unnamed.iter().filter(|&&seen| seen == at).count() + 1;
    unnamed.push(at);
    let base = format!("_{:02}{:02}", at.hour(), at.minute());
    if nth == 1 {
        base
    } else {
        format!("{base}-{nth}")
    }
}

/// An `@event`: its time (first positional argument, or `at:`), `until:`, `title:`, `alarm:`,
/// `repeat:` and note. `None` when its time is not a time of day.
fn read_event(element: &Element, unnamed: &mut Vec<TimeOfDay>) -> Option<(Event, Weekdays)> {
    let at = event_time(element)?;
    let args = element.data.args.as_ref();
    let named = |key: &str| args.and_then(|args| args.get(key)).and_then(plain_text);
    let id = match &element.id {
        Some(Id(id)) if !id.trim().is_empty() => id.trim().to_string(),
        _ => synthetic_id(at, unnamed),
    };
    let repeat = args
        .and_then(|args| args.get("repeat"))
        .map(weekdays)
        .unwrap_or_default();
    let event = Event {
        id,
        at,
        until: named("until").as_deref().and_then(TimeOfDay::parse),
        title: named("title")
            .map(|t| t.trim().to_string())
            .unwrap_or_default(),
        alarm: named("alarm").as_deref().and_then(Lead::parse),
        note: element
            .content
            .as_deref()
            .map(crate::prose::text_of)
            .unwrap_or_default(),
    };
    Some((event, repeat))
}

fn event_time(element: &Element) -> Option<TimeOfDay> {
    first_arg(element, "at")
        .as_deref()
        .and_then(TimeOfDay::parse)
}

/// The first positional argument, or the argument named `key`, as text.
fn first_arg(element: &Element, key: &str) -> Option<String> {
    let args = element.data.args.as_ref()?;
    args.unnamed()
        .next()
        .or_else(|| args.get(key))
        .and_then(plain_text)
}

/// A scalar as the text it was written as (`07:00`, `10m`, `2024`).
fn plain_text(value: &Value) -> Option<String> {
    match value.to_plain().ok()? {
        PlainValue::Text(s) => Some(s),
        PlainValue::Int(n) => Some(n.to_string()),
        PlainValue::Float(n) => Some(n.to_string()),
        _ => None,
    }
}

fn weekdays(value: &Value) -> Weekdays {
    let tokens: Vec<String> = match value.to_plain() {
        Ok(PlainValue::Array(items)) => items
            .into_iter()
            .filter_map(|item| match item {
                PlainValue::Text(s) => Some(s),
                _ => None,
            })
            .collect(),
        Ok(PlainValue::Text(s)) => vec![s],
        _ => Vec::new(),
    };
    Weekdays::from_days(tokens.iter().filter_map(|t| Day::from_token(t)))
}

fn event_element(event: &Event, repeat: Weekdays) -> Element {
    let mut named: Vec<(EntryKey, Member)> = Vec::new();
    let mut put = |key: &str, value: Value| {
        named.push((EntryKey::Name(key.to_string()), Member::Value(value)));
    };
    if let Some(until) = event.until {
        put("until", text(&until.to_string()));
    }
    let title = event.title.trim();
    if !title.is_empty() {
        put("title", text(title));
    }
    if let Some(lead) = event.alarm {
        put("alarm", text(&lead.to_string()));
    }
    if !repeat.is_empty() {
        put(
            "repeat",
            Value::Tuple(Tuple::from_unnamed(
                repeat
                    .days()
                    .map(|day| text(day.token()))
                    .collect::<Vec<_>>(),
            )),
        );
    }
    let note = event.note.trim();
    Element {
        name: Name::bare(EVENT),
        placement: Placement::Block,
        data: Data {
            args: Some(
                Tuple::try_from_parts([text(&event.at.to_string())], named)
                    .expect("event args are unique"),
            ),
            ..Default::default()
        },
        content: (!note.is_empty()).then(|| crate::prose::content_of(note)),
        id: Some(Id(event.id.clone())),
        connects: Vec::new(),
        span: Default::default(),
    }
}

/// How Nitium writes a file of its own and each element it adds: header lines together, a
/// blank line after them, each event's note as a `|` run.
fn printer_config() -> tomet_config::PrinterConfig {
    let mut config = tomet_config::PrinterConfig::default();
    let format = &mut config.format;
    format.attribute_blank_between = Some(false);
    format.attribute_blank_after = Some(true);
    format.elements.insert(
        EVENT.to_string(),
        tomet_config::ElementConfig {
            content_style: Some(tomet_style::ContentLayout::Pipe),
            ..Default::default()
        },
    );
    config
}

/// One element as it stands on its own lines, without the newline after it.
fn element_text(element: &Element) -> String {
    let doc = Document::new(
        Vec::new(),
        vec![Block::Element(element.clone())],
        Default::default(),
    );
    tomet_printer::document_to_tmt_with_config(&doc, &printer_config())
        .trim_end()
        .to_string()
}

fn skip_element(id: &str) -> Element {
    Element {
        name: Name::bare(SKIP),
        placement: Placement::Block,
        data: Data {
            args: Some(Tuple::from_unnamed(vec![text(id)])),
            ..Default::default()
        },
        content: None,
        id: None,
        connects: Vec::new(),
        span: Default::default(),
    }
}

fn text(s: &str) -> Value {
    Value::from(cotomet::Scalar::Text(s.to_string()))
}
