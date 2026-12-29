//! Markdown, as mod authors write it for GitHub: with plenty of raw HTML.
//!
//! `pulldown-cmark` turns the source into HTML, so Markdown and embedded tags
//! arrive as one stream. [`parse`] flattens that into a list of [`Block`]s,
//! ignoring what it doesn't know, and [`Markdown`] draws them.

use std::ops::Range;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Div, ElementId, FontStyle, FontWeight, HighlightStyle, InteractiveText,
    IntoElement, RenderOnce, SharedString, StrikethroughStyle, StyledText, UnderlineStyle, Window,
    div, img, prelude::*, px, relative,
};

use crate::theme::{ActiveTheme as _, Theme, mix};

#[derive(Debug, Default, PartialEq)]
struct Block {
    kind: Kind,
    center: bool,
    quoted: bool,
}

#[derive(Debug, Default, PartialEq)]
enum Kind {
    Text(Inline),
    Heading(u8, Inline),
    /// A list item; `None` marks a further paragraph of the one above.
    Item(usize, Option<String>, Inline),
    Code(String),
    Images(Vec<Image>),
    /// Rows of cells, the first of them the header.
    Table(Vec<Vec<Inline>>),
    #[default]
    Rule,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Format {
    bold: bool,
    italic: bool,
    code: bool,
    strike: bool,
}

#[derive(Debug, Default, PartialEq)]
struct Inline {
    text: String,
    /// In order, without gaps between or overlaps.
    formats: Vec<(Range<usize>, Format)>,
    links: Vec<(Range<usize>, String)>,
}

#[derive(Debug, PartialEq)]
struct Image {
    url: String,
    alt: String,
    width: Option<f32>,
    link: Option<String>,
}

impl Inline {
    fn push(&mut self, text: &str, format: Format, link: Option<&str>) {
        let start = self.text.len();
        self.text.push_str(text);
        let range = start..self.text.len();
        if range.is_empty() {
            return;
        }
        match self.formats.last_mut() {
            Some((last, same)) if *same == format => last.end = range.end,
            _ => self.formats.push((range.clone(), format)),
        }
        if let Some(link) = link {
            match self.links.last_mut() {
                Some((last, same)) if same == link && last.end == start => last.end = range.end,
                _ => self.links.push((range, link.to_string())),
            }
        }
    }

    fn trim_end(&mut self) {
        let len = self.text.trim_end().len();
        self.text.truncate(len);
        self.formats.retain_mut(|(range, _)| {
            range.end = range.end.min(len);
            range.start < range.end
        });
        self.links.retain_mut(|(range, _)| {
            range.end = range.end.min(len);
            range.start < range.end
        });
    }
}

/// One piece of an HTML document.
#[derive(Debug, PartialEq)]
enum Token<'a> {
    Open(String, Vec<(String, String)>),
    Close(String),
    Text(&'a str),
}

/// Split `html` into tags and text. A `<` that doesn't start a tag is text.
fn tokenize(html: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let mut rest = html;
    let mut text_len = 0;
    while let Some(lt) = rest[text_len..].find('<').map(|ix| ix + text_len) {
        let after = &rest[lt + 1..];
        let (token, len) = if let Some(comment) = after.strip_prefix("!--") {
            let len = comment.find("-->").map_or(after.len(), |ix| ix + 6);
            (None, len)
        } else if after.starts_with(|c: char| c.is_ascii_alphabetic() || "/!?".contains(c)) {
            let len = tag_len(after);
            (tag(&after[..len - 1]), len)
        } else {
            text_len = lt + 1;
            continue;
        };
        if lt > 0 {
            tokens.push(Token::Text(&rest[..lt]));
        }
        tokens.extend(token);
        rest = &after[len.min(after.len())..];
        text_len = 0;
    }
    if !rest.is_empty() {
        tokens.push(Token::Text(rest));
    }
    tokens
}

/// Bytes up to and including the `>` that ends a tag, skipping quoted ones.
fn tag_len(tag: &str) -> usize {
    let mut quote = None;
    for (ix, c) in tag.char_indices() {
        match (quote, c) {
            (None, '>') => return ix + 1,
            (None, '"' | '\'') => quote = Some(c),
            (Some(open), _) if open == c => quote = None,
            _ => {}
        }
    }
    // Unterminated: take everything, as if closed at the end.
    tag.len() + 1
}

fn tag<'a>(source: &str) -> Option<Token<'a>> {
    let name_end = |s: &str| {
        s.find(|c: char| !c.is_ascii_alphanumeric())
            .unwrap_or(s.len())
    };
    if let Some(close) = source.strip_prefix('/') {
        return Some(Token::Close(close[..name_end(close)].to_lowercase()));
    }
    let end = name_end(source);
    if end == 0 {
        return None;
    }
    let (name, mut rest) = source.split_at(end);
    let mut attributes = Vec::new();
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
        if rest.is_empty() {
            break;
        }
        let end = rest
            .find(|c: char| c.is_whitespace() || c == '=' || c == '/')
            .unwrap_or(rest.len())
            .max(1);
        let Some((key, after)) = rest.split_at_checked(end) else {
            break;
        };
        rest = after.trim_start();
        let mut value = "";
        if let Some(after) = rest.strip_prefix('=') {
            let after = after.trim_start();
            let quote = after.chars().next().filter(|c| matches!(c, '"' | '\''));
            (value, rest) = match quote {
                Some(quote) => after[1..].split_once(quote).unwrap_or((&after[1..], "")),
                None => after.split_at(after.find(char::is_whitespace).unwrap_or(after.len())),
            };
        }
        attributes.push((key.to_lowercase(), decode(value)));
    }
    Some(Token::Open(name.to_lowercase(), attributes))
}

/// Resolve character references.
fn decode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let decoded = rest[1..].split_once(';').and_then(|(name, after)| {
            let c = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => '\u{a0}',
                "copy" => '©',
                "reg" => '®',
                "trade" => '™',
                "hellip" => '…',
                "mdash" => '—',
                "ndash" => '–',
                "bull" => '•',
                "middot" => '·',
                "times" => '×',
                "rarr" => '→',
                "larr" => '←',
                _ => {
                    let code = name.strip_prefix('#')?;
                    let code = match code.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16),
                        None => code.parse(),
                    };
                    char::from_u32(code.ok()?)?
                }
            };
            Some((c, after))
        });
        match decoded {
            Some((c, after)) => {
                out.push(c);
                rest = after;
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn parse(source: &str) -> Vec<Block> {
    use pulldown_cmark::{Options, Parser, html};
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_GFM;
    let mut rendered = String::new();
    html::push_html(&mut rendered, Parser::new_ext(source, options));

    let mut builder = Builder::default();
    for token in tokenize(&rendered) {
        match token {
            Token::Open(name, attributes) => builder.open(&name, &attributes),
            Token::Close(name) => builder.close(&name),
            Token::Text(text) => builder.text(&decode(text)),
        }
    }
    builder.flush();
    builder.blocks
}

/// Collects the block being read and what applies to it.
#[derive(Default)]
struct Builder {
    blocks: Vec<Block>,
    inline: Inline,
    images: Vec<Image>,
    bold: usize,
    italic: usize,
    code: usize,
    strike: usize,
    link: Option<String>,
    heading: Option<u8>,
    /// Open lists, with the next number of the ordered ones.
    lists: Vec<Option<u32>>,
    /// The bullet of a list item whose text hasn't come yet.
    marker: Option<String>,
    quotes: usize,
    /// Whether each open `<p>`, `<div>`, … is centered.
    centered: Vec<bool>,
    pre: Option<String>,
    table: Option<Vec<Vec<Inline>>>,
    /// Inside `<script>` or `<style>`.
    hidden: bool,
}

impl Builder {
    fn open(&mut self, name: &str, attributes: &[(String, String)]) {
        let attribute = |key: &str| {
            attributes
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.as_str())
        };
        match name {
            "b" | "strong" => self.bold += 1,
            "i" | "em" => self.italic += 1,
            "code" | "kbd" => self.code += 1,
            "s" | "del" | "strike" => self.strike += 1,
            "a" => {
                self.link = attribute("href")
                    .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
                    .map(Into::into)
            }
            "br" => {
                // Text already on this line keeps its trailing space out.
                self.inline.trim_end();
                if !self.inline.text.is_empty() {
                    self.push("\n");
                }
            }
            "img" => self.image(attribute("src"), attribute("alt"), attribute("width")),
            "input" => self.push(if attribute("checked").is_some() {
                "☑ "
            } else {
                "☐ "
            }),
            "hr" => {
                self.flush();
                self.block(Kind::Rule);
            }
            "p" | "div" | "center" => {
                self.flush();
                let center = name == "center" || attribute("align") == Some("center");
                self.centered.push(center || self.is_centered());
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush();
                self.heading = name[1..].parse().ok();
                self.centered
                    .push(attribute("align") == Some("center") || self.is_centered());
            }
            "summary" => {
                self.flush();
                self.bold += 1;
            }
            "ul" => {
                self.flush();
                self.lists.push(None);
            }
            "ol" => {
                self.flush();
                let start = attribute("start").and_then(|n| n.parse().ok());
                self.lists.push(Some(start.unwrap_or(1)));
            }
            "li" => {
                self.flush();
                self.marker = Some(match self.lists.last_mut() {
                    Some(Some(number)) => {
                        *number += 1;
                        format!("{}.", *number - 1)
                    }
                    _ => "•".into(),
                });
            }
            "blockquote" => {
                self.flush();
                self.quotes += 1;
            }
            "pre" => {
                self.flush();
                self.pre = Some(String::new());
            }
            "table" => {
                self.flush();
                self.table = Some(Vec::new());
            }
            "tr" => {
                if let Some(rows) = &mut self.table {
                    rows.push(Vec::new());
                }
            }
            "script" | "style" => self.hidden = true,
            _ => {}
        }
    }

    fn close(&mut self, name: &str) {
        match name {
            "b" | "strong" => self.bold = self.bold.saturating_sub(1),
            "i" | "em" => self.italic = self.italic.saturating_sub(1),
            "code" | "kbd" => self.code = self.code.saturating_sub(1),
            "s" | "del" | "strike" => self.strike = self.strike.saturating_sub(1),
            "a" => self.link = None,
            "p" | "div" | "center" => {
                self.flush();
                self.centered.pop();
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush();
                self.heading = None;
                self.centered.pop();
            }
            "summary" => {
                self.flush();
                self.bold = self.bold.saturating_sub(1);
            }
            "ul" | "ol" => {
                self.flush();
                self.lists.pop();
                self.marker = None;
            }
            "li" | "details" => self.flush(),
            "blockquote" => {
                self.flush();
                self.quotes = self.quotes.saturating_sub(1);
            }
            "pre" => {
                if let Some(code) = self.pre.take() {
                    self.block(Kind::Code(code.trim_end().to_string()));
                }
            }
            "td" | "th" => {
                self.inline.trim_end();
                let cell = std::mem::take(&mut self.inline);
                if let Some(row) = self.table.as_mut().and_then(|rows| rows.last_mut()) {
                    row.push(cell);
                }
            }
            "table" => {
                if let Some(mut rows) = self.table.take() {
                    rows.retain(|row| !row.is_empty());
                    if !rows.is_empty() {
                        self.block(Kind::Table(rows));
                    }
                }
                // Images from inside its cells, which only hold text.
                self.flush();
            }
            "script" | "style" => self.hidden = false,
            _ => {}
        }
    }

    fn text(&mut self, text: &str) {
        if self.hidden {
            return;
        }
        if let Some(code) = &mut self.pre {
            code.push_str(text);
            return;
        }
        // Whitespace collapses as in HTML. No-break spaces stay.
        let is_space = |c: char| c.is_ascii_whitespace();
        let mut collapsed = String::with_capacity(text.len());
        let mut after_space =
            self.inline.text.is_empty() || self.inline.text.ends_with([' ', '\n']);
        for c in text.chars() {
            if !is_space(c) {
                collapsed.push(c);
            } else if !after_space {
                collapsed.push(' ');
            }
            after_space = is_space(c);
        }
        self.push(&collapsed);
    }

    fn push(&mut self, text: &str) {
        // Text after a row of images starts a new block.
        if !self.images.is_empty() && self.table.is_none() && !text.trim().is_empty() {
            self.flush();
        }
        let format = Format {
            bold: self.bold > 0,
            italic: self.italic > 0,
            code: self.code > 0,
            strike: self.strike > 0,
        };
        self.inline.push(text, format, self.link.as_deref());
    }

    fn image(&mut self, src: Option<&str>, alt: Option<&str>, width: Option<&str>) {
        let Some(url) = src.filter(|url| url.starts_with("https://") || url.starts_with("http://"))
        else {
            return;
        };
        if self.table.is_none() && !self.inline.text.trim().is_empty() {
            self.flush();
        }
        self.images.push(Image {
            url: url.into(),
            alt: alt.unwrap_or_default().into(),
            width: width.and_then(|w| w.trim_end_matches("px").parse().ok()),
            link: self.link.clone(),
        });
    }

    fn is_centered(&self) -> bool {
        self.centered.last().copied().unwrap_or_default()
    }

    fn block(&mut self, kind: Kind) {
        self.blocks.push(Block {
            kind,
            center: self.is_centered(),
            quoted: self.quotes > 0,
        });
    }

    /// End the text or images read so far as a block.
    fn flush(&mut self) {
        if self.table.is_some() {
            return;
        }
        let mut inline = std::mem::take(&mut self.inline);
        inline.trim_end();
        if !inline.text.is_empty() {
            let kind = match (self.heading, self.lists.len()) {
                (Some(level), _) => Kind::Heading(level, inline),
                (None, 0) => Kind::Text(inline),
                (None, depth) => Kind::Item(depth - 1, self.marker.take(), inline),
            };
            self.block(kind);
        }
        if !self.images.is_empty() {
            let images = std::mem::take(&mut self.images);
            self.block(Kind::Images(images));
        }
    }
}

/// Parsed Markdown. Parse once and keep it; cloning is cheap.
#[derive(Clone)]
pub struct Document(Arc<[Block]>);

impl Document {
    pub fn parse(source: &str) -> Self {
        Self(parse(source).into())
    }

    /// The start of the running text, for previews.
    pub fn excerpt(&self, max_chars: usize) -> String {
        let texts = self.0.iter().filter_map(|block| match &block.kind {
            Kind::Text(inline) | Kind::Item(_, _, inline) => Some(inline.text.as_str()),
            _ => None,
        });
        let mut excerpt = String::new();
        for text in texts {
            if excerpt.chars().count() >= max_chars {
                break;
            }
            if !excerpt.is_empty() {
                excerpt.push(' ');
            }
            excerpt.push_str(&text.replace('\n', " "));
        }
        excerpt.chars().take(max_chars).collect()
    }
}

/// Draws a [`Document`] as wide as its parent.
#[derive(IntoElement)]
pub struct Markdown {
    id: ElementId,
    document: Document,
}

impl Markdown {
    pub fn new(id: impl Into<ElementId>, document: &Document) -> Self {
        Self {
            id: id.into(),
            document: document.clone(),
        }
    }
}

impl RenderOnce for Markdown {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let blocks = &self.document.0;
        div()
            .id(self.id)
            .flex()
            .flex_col()
            .w_full()
            .text_size(px(14.5))
            .line_height(relative(1.6))
            .children(blocks.iter().enumerate().map(|(ix, block)| {
                let previous = ix.checked_sub(1).map(|ix| &blocks[ix].kind);
                let gap = match (previous, &block.kind) {
                    (None, _) => 0.0,
                    (_, Kind::Heading(..)) => 24.0,
                    (Some(Kind::Item(..)), Kind::Item(..)) => 4.0,
                    (Some(Kind::Heading(..)), _) => 8.0,
                    _ => 12.0,
                };
                div()
                    .mt(px(gap))
                    .when(block.center, |el| el.text_center())
                    .when(block.quoted, |el| {
                        el.pl_4()
                            .border_l_2()
                            .border_color(theme.primary.opacity(0.5))
                            .text_color(theme.muted_foreground)
                    })
                    .child(render_block(ix, block, theme))
            }))
    }
}

fn render_block(ix: usize, block: &Block, theme: &Theme) -> AnyElement {
    match &block.kind {
        Kind::Text(inline) => render_inline(ix, inline, theme),
        Kind::Heading(level, inline) => div()
            .text_size(px(match level {
                1 => 23.0,
                2 => 19.0,
                3 => 16.5,
                _ => 15.0,
            }))
            .line_height(relative(1.3))
            .font_weight(FontWeight::SEMIBOLD)
            .child(render_inline(ix, inline, theme))
            .into_any_element(),
        Kind::Item(depth, marker, inline) => div()
            .flex()
            .text_left()
            .pl(px(6.0 + 20.0 * *depth as f32))
            .child(
                div()
                    .flex_none()
                    .min_w(px(20.0))
                    .pr_1()
                    .text_color(theme.muted_foreground)
                    .children(marker.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(render_inline(ix, inline, theme)),
            )
            .into_any_element(),
        Kind::Code(code) => div()
            .id(ix)
            .overflow_x_scroll()
            .px_4()
            .py_3()
            .rounded_lg()
            .bg(theme.card)
            .border_1()
            .border_color(theme.border)
            .font_family(theme.mono_font.clone())
            .text_size(px(13.0))
            .text_left()
            .whitespace_nowrap()
            .child(code.clone())
            .into_any_element(),
        Kind::Images(images) => div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .when(block.center, |el| el.justify_center())
            .children(
                images
                    .iter()
                    .enumerate()
                    .map(|(image_ix, image)| render_image(image_ix, image, theme)),
            )
            .into_any_element(),
        Kind::Table(rows) => {
            let columns = rows.iter().map(Vec::len).max().unwrap_or(1);
            div()
                .rounded_lg()
                .border_1()
                .border_color(theme.border)
                .children(rows.iter().enumerate().map(|(row_ix, row)| {
                    div()
                        .flex()
                        .when(row_ix > 0, |el| el.border_t_1().border_color(theme.border))
                        .when(row_ix == 0, |el| el.font_weight(FontWeight::SEMIBOLD))
                        .children(row.iter().enumerate().map(|(cell_ix, cell)| {
                            div()
                                .w(relative(1.0 / columns as f32))
                                .min_w_0()
                                .px_3()
                                .py_2()
                                .child(render_inline(row_ix * columns + cell_ix, cell, theme))
                        }))
                }))
                .into_any_element()
        }
        Kind::Rule => div()
            .my_2()
            .h_px()
            .w_full()
            .bg(theme.border)
            .into_any_element(),
    }
}

fn render_inline(id: usize, inline: &Inline, theme: &Theme) -> AnyElement {
    let link_color = mix(theme.primary, theme.foreground, 0.1);
    let highlights = split_at_links(inline)
        .into_iter()
        .map(|(range, format, link)| {
            let style = HighlightStyle {
                color: link.then_some(link_color),
                font_weight: format.bold.then_some(FontWeight::SEMIBOLD),
                font_style: format.italic.then_some(FontStyle::Italic),
                background_color: format
                    .code
                    .then(|| mix(theme.background, theme.foreground, 0.1)),
                underline: link.then(|| UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(link_color.opacity(0.4)),
                    wavy: false,
                }),
                strikethrough: format.strike.then(|| StrikethroughStyle {
                    thickness: px(1.0),
                    color: None,
                }),
                fade_out: None,
            };
            (range, style)
        });
    let code = inline
        .formats
        .iter()
        .filter(|(_, format)| format.code)
        .map(|(range, _)| (range.clone(), theme.mono_font.clone()));
    let text = StyledText::new(SharedString::from(&inline.text))
        .with_highlights(highlights)
        .with_font_family_overrides(code);
    if inline.links.is_empty() {
        return text.into_any_element();
    }
    let (ranges, urls): (Vec<_>, Vec<_>) = inline.links.iter().cloned().unzip();
    InteractiveText::new(("text", id), text)
        .on_click(ranges, move |ix, _, cx| cx.open_url(&urls[ix]))
        .into_any_element()
}

/// The formatted ranges, cut wherever a link starts or ends, each with
/// whether it is part of one.
fn split_at_links(inline: &Inline) -> Vec<(Range<usize>, Format, bool)> {
    let mut pieces = Vec::new();
    for (range, format) in &inline.formats {
        let mut start = range.start;
        for (link, _) in &inline.links {
            let from = link.start.clamp(start, range.end);
            let to = link.end.clamp(start, range.end);
            if from < to {
                pieces.push((start..from, *format, false));
                pieces.push((from..to, *format, true));
                start = to;
            }
        }
        pieces.push((start..range.end, *format, false));
    }
    pieces.retain(|(range, ..)| !range.is_empty());
    pieces
}

fn render_image(ix: usize, image: &Image, theme: &Theme) -> AnyElement {
    let alt = SharedString::from(&image.alt);
    let muted = theme.muted_foreground;
    // A height relative to a parent without one leaves it to the aspect
    // ratio, so an image too wide for the page shrinks in both directions.
    let picture = img(image.url.clone())
        .h_full()
        .max_w_full()
        .rounded_md()
        .when_some(image.width, |el, width| el.w(px(width)))
        .with_fallback(move || {
            div()
                .text_color(muted)
                .child(alt.clone())
                .into_any_element()
        });
    let wrapper: Div = div().max_w_full();
    match &image.link {
        Some(link) => {
            let link = link.clone();
            wrapper
                .id(ix)
                .cursor_pointer()
                .on_click(move |_, _, cx| cx.open_url(&link))
                .child(picture)
                .into_any_element()
        }
        None => wrapper.child(picture).into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::{Block, Format, Kind, decode, parse, split_at_links};

    fn kinds(source: &str) -> Vec<Kind> {
        parse(source).into_iter().map(|block| block.kind).collect()
    }

    fn texts(source: &str) -> Vec<String> {
        parse(source)
            .into_iter()
            .map(|Block { kind, .. }| match kind {
                Kind::Text(inline) => inline.text,
                Kind::Heading(level, inline) => format!("h{level} {}", inline.text),
                Kind::Item(depth, marker, inline) => {
                    format!("{depth}{} {}", marker.unwrap_or_default(), inline.text)
                }
                Kind::Code(code) => format!("code {code}"),
                Kind::Images(images) => format!("{} images", images.len()),
                Kind::Table(rows) => format!("{} rows", rows.len()),
                Kind::Rule => "rule".into(),
            })
            .collect()
    }

    #[test]
    fn blocks_come_out_in_order() {
        assert_eq!(
            texts("# Title\n\nOne\ntwo\n\n- a\n  1. b\n  2. c\n- d\n\n---\n\n```\nx  y\n```"),
            [
                "h1 Title",
                "One two",
                "0• a",
                "11. b",
                "12. c",
                "0• d",
                "rule",
                "code x  y"
            ]
        );
    }

    #[test]
    fn html_and_markdown_mix() {
        let blocks = parse(
            "<p align=\"center\"><img src=\"https://a/b.png\" width=\"300\"><br>Hi <b>you</b></p>\n\n\
             <details><summary>More</summary>\n\nInside **here**\n\n</details>",
        );
        assert!(blocks[0].center && blocks[1].center && !blocks[2].center);
        let Kind::Images(images) = &blocks[0].kind else {
            panic!("expected images: {blocks:?}");
        };
        assert_eq!(images[0].width, Some(300.0));
        let Kind::Text(hi) = &blocks[1].kind else {
            panic!("expected text: {blocks:?}");
        };
        assert_eq!(hi.text, "Hi you");
        assert_eq!(hi.formats[1].0, 3..6);
        assert_eq!(blocks.len(), 4);
    }

    #[test]
    fn a_linked_badge_keeps_its_link() {
        let kinds = kinds("[![CI](https://a/badge.svg)](https://a/ci) [![](https://a/c.svg)](x)");
        let [Kind::Images(images)] = &kinds[..] else {
            panic!("expected one row of images: {kinds:?}");
        };
        assert_eq!(images[0].link.as_deref(), Some("https://a/ci"));
        assert_eq!(images[1].link, None, "only web links open");
    }

    #[test]
    fn links_split_formatted_text() {
        let blocks = kinds("**see [this](https://a) now**");
        let [Kind::Text(inline)] = &blocks[..] else {
            panic!("expected one paragraph: {blocks:?}");
        };
        let bold = Format {
            bold: true,
            ..Format::default()
        };
        assert_eq!(
            split_at_links(inline),
            [
                (0..4, bold, false),
                (4..8, bold, true),
                (8..12, bold, false)
            ]
        );
    }

    #[test]
    fn tables_keep_their_cells() {
        let blocks = kinds("| a | b |\n|---|---|\n| 1 | `2` |");
        let [Kind::Table(rows)] = &blocks[..] else {
            panic!("expected a table: {blocks:?}");
        };
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1][1].text, "2");
    }

    #[test]
    fn broken_html_is_tolerated() {
        assert_eq!(texts("a < b and <notatag> c"), ["a < b and c"]);
        assert_eq!(texts("<!-- hidden -->shown"), ["shown"]);
        assert!(texts("<img src=\"https://a").len() <= 1);
        parse("<a href='x");
        parse("</p></li></ul><td>");
        parse("<p =\u{e9}=>");
    }

    #[test]
    fn character_references_decode() {
        assert_eq!(
            decode("a &amp; b &#39;&#x41;&bogus; &"),
            "a & b 'A&bogus; &"
        );
    }
}
