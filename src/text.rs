//! Text engine backed by Mini Program logic-layer `OffscreenCanvas.measureText`.

use std::{fmt::Write as _, sync::Arc};

use nsh_core::{
    AttributedText, DecorationStyle, Points, ResolvedTextStyle, Size, TextAlign, TextEngine,
    TextLayout, TextTransform,
    geometry::{Point, point, size},
};

use crate::encode::color;

/// Measures advance widths in the host's fonts.
pub trait Measure {
    /// Returns the advance width of `text` in CSS `font` shorthand.
    fn width(&self, font: &str, text: &str) -> f32;
}

/// Deterministic `Measure` implementation for host unit tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct ApproxMeasure;

impl Measure for ApproxMeasure {
    fn width(&self, font: &str, text: &str) -> f32 {
        let size = font_size_of(font);
        text.chars()
            .map(|c| if is_cjk(c) { size } else { size * 0.55 })
            .sum()
    }
}

fn font_size_of(font: &str) -> f32 {
    font.split_whitespace()
        .find_map(|part| part.strip_suffix("px")?.parse().ok())
        .unwrap_or(14.0)
}

#[cfg(all(feature = "browser", target_arch = "wasm32"))]
pub(crate) fn canvas_width(font: &nsh_core::canvas::CanvasFont, text: &str) -> f32 {
    crate::ffi::measure_text(&crate::canvas::font_css(font), text)
}

#[cfg(all(feature = "browser", target_arch = "wasm32"))]
pub(crate) fn canvas_extent(font: &nsh_core::canvas::CanvasFont) -> (f32, f32) {
    (font.size.0 * 0.93, font.size.0 * 0.24)
}

/// Style properties of a single styled run.
#[derive(Debug, Clone, PartialEq)]
pub struct RunStyle {
    font: String,
    pub css: String,
    size: f32,
    line_height: f32,
    letter_spacing: f32,
    transform: TextTransform,
}

/// One styled run positioned within a text box.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub height: f32,
    pub style: usize,
}

/// One laid-out line of text runs.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub runs: Vec<Run>,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Line {
    pub fn text(&self) -> String {
        self.runs.iter().map(|r| r.text.as_str()).collect()
    }
}

/// Final text layout attached to `MountItem::Text`.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub styles: Vec<RunStyle>,
    pub lines: Vec<Line>,
    attachments: Vec<Option<Point<Points>>>,
}

/// Prepared text ready for measurement and line breaking.
#[derive(Debug, Clone)]
pub struct Prepared {
    styles: Vec<RunStyle>,
    align: TextAlign,
    max_lines: u32,
    no_wrap: bool,
    empty_line: f32,
    paragraphs: Vec<Vec<Piece>>,
    attachments: usize,
}

#[derive(Debug, Clone)]
struct Segment {
    text: String,
    style: usize,
    width: f32,
    attachment: Option<(usize, f32)>,
}

#[derive(Debug, Clone)]
struct Piece {
    segments: Vec<Segment>,
    width: f32,
    trimmed: f32,
}

#[derive(Default)]
struct Building {
    segments: Vec<Segment>,
    width: f32,
    trimmed: f32,
}

/// `TextEngine` implementation over a host `Measure` provider.
#[derive(Debug, Clone, Default)]
pub struct MiniProgramTextEngine<M> {
    measure: M,
}

impl<M: Measure> MiniProgramTextEngine<M> {
    pub fn new(measure: M) -> Self {
        MiniProgramTextEngine { measure }
    }

    fn width(&self, style: &RunStyle, text: &str) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        self.measure.width(&style.font, text) + style.letter_spacing * text.chars().count() as f32
    }

    fn break_lines(&self, prepared: &Prepared, max_width: Option<f32>) -> Vec<Building> {
        let limit = match prepared.no_wrap {
            true => None,
            false => max_width,
        };
        let mut lines = Vec::new();
        for pieces in &prepared.paragraphs {
            let mut line = Building::default();
            for piece in pieces {
                if let Some(limit) = limit
                    && !line.segments.is_empty()
                    && line.width + piece.trimmed > limit + 0.01
                {
                    lines.push(std::mem::take(&mut line));
                }
                line.segments.extend(piece.segments.iter().cloned());
                line.trimmed = line.width + piece.trimmed;
                line.width += piece.width;
            }
            lines.push(line);
        }
        if prepared.max_lines > 0 {
            lines.truncate(prepared.max_lines as usize);
        }
        lines
    }

    fn metrics(prepared: &Prepared, segments: &[Segment]) -> (f32, f32) {
        let (mut above, mut below) = (0.0f32, 0.0f32);
        for segment in segments {
            let style = &prepared.styles[segment.style];
            let (a, b) = match segment.attachment {
                Some((_, height)) => (height, 0.0),
                None => {
                    let a = style.line_height / 2.0 + 0.3 * style.size;
                    (a, style.line_height - a)
                }
            };
            above = above.max(a);
            below = below.max(b);
        }
        if above + below <= 0.0 {
            return (prepared.empty_line, prepared.empty_line / 2.0);
        }
        (above + below, above)
    }

    fn lines(&self, prepared: &Prepared, max_width: Option<f32>, width: f32) -> Layout {
        let mut lines = Vec::new();
        let mut attachments = vec![None; prepared.attachments];
        let mut y = 0.0;
        for built in self.break_lines(prepared, max_width) {
            let (height, baseline) = Self::metrics(prepared, &built.segments);
            let x0 = match prepared.align {
                TextAlign::Center => (width - built.trimmed) / 2.0,
                TextAlign::Right => width - built.trimmed,
                TextAlign::Auto | TextAlign::Left | TextAlign::Justify => 0.0,
            };
            let mut runs: Vec<Run> = Vec::new();
            let mut x = x0;
            for segment in &built.segments {
                let style = &prepared.styles[segment.style];
                if let Some((index, h)) = segment.attachment {
                    attachments[index] = Some(point(Points(x), Points(y + baseline - h)));
                } else if let Some(last) = runs.last_mut()
                    && last.style == segment.style
                    && (last.x + self.width(style, &last.text) - x).abs() < 0.5
                {
                    last.text.push_str(&segment.text);
                } else {
                    let a = style.line_height / 2.0 + 0.3 * style.size;
                    runs.push(Run {
                        text: segment.text.clone(),
                        x,
                        y: y + baseline - a,
                        height: style.line_height,
                        style: segment.style,
                    });
                }
                x += segment.width;
            }
            if let Some(last) = runs.last_mut() {
                let kept = last.text.trim_end().len();
                last.text.truncate(kept);
            }
            lines.push(Line {
                runs,
                x: x0,
                y,
                width: built.trimmed,
                height,
            });
            y += height;
        }
        Layout {
            styles: prepared.styles.clone(),
            lines,
            attachments,
        }
    }
}

const DEFAULT_FAMILY: &str = "'PingFang SC','Helvetica Neue',Helvetica,Arial,sans-serif";

fn family(name: Option<&str>) -> String {
    name.map_or_else(
        || DEFAULT_FAMILY.to_owned(),
        |f| format!("'{f}',{DEFAULT_FAMILY}"),
    )
}

pub(crate) fn font_css(size: f32, weight: u16, italic: bool, name: Option<&str>) -> String {
    format!(
        "font-style:{};font-weight:{weight};font-size:{size}px;font-family:{};",
        if italic { "italic" } else { "normal" },
        family(name)
    )
}

fn run_style(style: &ResolvedTextStyle) -> RunStyle {
    let size = style.font_size.0;
    let name = style.font_family.as_ref().map(|f| f.name());
    let italic = if style.italic { "italic" } else { "normal" };
    let font = format!(
        "{italic} {} {size}px {}",
        style.font_weight,
        family(name.as_deref())
    );
    let mut css = font_css(size, style.font_weight, style.italic, name.as_deref());
    let _ = write!(css, "color:{};", color(style.color));
    let d = style.decoration;
    if !d.is_none() {
        let lines = match (d.underline, d.line_through) {
            (true, true) => "underline line-through",
            (true, false) => "underline",
            _ => "line-through",
        };
        let kind = match style.decoration_style {
            DecorationStyle::Double => "double",
            DecorationStyle::Dotted => "dotted",
            DecorationStyle::Dashed => "dashed",
            DecorationStyle::Wavy => "wavy",
            _ => "solid",
        };
        let _ = write!(css, "text-decoration:{lines} {kind};");
        if let Some(c) = style.decoration_color {
            let _ = write!(css, "text-decoration-color:{};", color(c));
        }
    }
    if style.letter_spacing.0 != 0.0 {
        let _ = write!(css, "letter-spacing:{}px;", style.letter_spacing.0);
    }
    let line_height = Some(style.line_height.0)
        .filter(|h| *h > 0.0)
        .unwrap_or(size * 1.2);
    RunStyle {
        font,
        css,
        size,
        line_height,
        letter_spacing: style.letter_spacing.0,
        transform: style.transform,
    }
}

fn transformed(text: &str, transform: TextTransform) -> String {
    match transform {
        TextTransform::Uppercase => text.to_uppercase(),
        TextTransform::Lowercase => text.to_lowercase(),
        TextTransform::Capitalize => {
            let mut out = String::with_capacity(text.len());
            let mut start = true;
            for c in text.chars() {
                if start && c.is_alphabetic() {
                    out.extend(c.to_uppercase());
                } else {
                    out.push(c);
                }
                start = c.is_whitespace();
            }
            out
        }
        _ => text.to_owned(),
    }
}

impl<M: Measure> TextEngine for MiniProgramTextEngine<M> {
    type Prepared = Prepared;

    fn prepare(&self, text: &AttributedText) -> Prepared {
        let mut styles: Vec<RunStyle> = text.spans.iter().map(|s| run_style(&s.style)).collect();
        if styles.is_empty() {
            styles.push(run_style(&ResolvedTextStyle::default()));
        }
        let mut char_styles = Vec::with_capacity(text.text.len());
        let mut span = 0;
        let mut offset = 0u32;
        let mut attachment_at = std::collections::HashMap::new();
        for (i, a) in text.attachments.iter().enumerate() {
            attachment_at.insert(a.index, (i, a.width.0, a.height.0));
        }
        let mut char_attachments = Vec::with_capacity(text.text.len());
        for c in text.text.chars() {
            while span + 1 < text.spans.len() && offset >= text.spans[span].end {
                span += 1;
            }
            char_styles.push(span.min(styles.len() - 1));
            char_attachments.push(match c {
                '\u{FFFC}' => attachment_at.get(&offset).copied(),
                _ => None,
            });
            offset += c.len_utf16() as u32;
        }
        let mut index = 0;
        let paragraphs =
            text.text
                .split('\n')
                .map(|paragraph| {
                    let pieces = pieces(paragraph)
                        .into_iter()
                        .map(|piece| {
                            let mut segments: Vec<Segment> = Vec::new();
                            for c in piece.chars() {
                                let style = char_styles[index];
                                if let Some((i, width, height)) = char_attachments[index] {
                                    segments.push(Segment {
                                        text: String::new(),
                                        style,
                                        width,
                                        attachment: Some((i, height)),
                                    });
                                } else {
                                    match segments.last_mut() {
                                        Some(last)
                                            if last.style == style && last.attachment.is_none() =>
                                        {
                                            last.text.push(c)
                                        }
                                        _ => segments.push(Segment {
                                            text: c.to_string(),
                                            style,
                                            width: 0.0,
                                            attachment: None,
                                        }),
                                    }
                                }
                                index += 1;
                            }
                            let mut width = 0.0;
                            let mut trimmed = 0.0;
                            let count = segments.len();
                            for (n, segment) in segments.iter_mut().enumerate() {
                                if segment.attachment.is_none() {
                                    let style = &styles[segment.style];
                                    segment.text = transformed(&segment.text, style.transform);
                                    segment.width = self.width(style, &segment.text);
                                }
                                trimmed = width
                                    + match n + 1 == count && segment.attachment.is_none() {
                                        true => self
                                            .width(&styles[segment.style], segment.text.trim_end()),
                                        false => segment.width,
                                    };
                                width += segment.width;
                            }
                            Piece {
                                segments,
                                width,
                                trimmed,
                            }
                        })
                        .collect();
                    index += 1;
                    pieces
                })
                .collect();
        let empty_line = styles[0].line_height;
        Prepared {
            styles,
            align: text.align,
            max_lines: text.max_lines,
            no_wrap: text.no_wrap,
            empty_line,
            paragraphs,
            attachments: text.attachments.len(),
        }
    }

    fn measure(&self, prepared: &Prepared, max_width: Option<Points>) -> Size<Points> {
        let layout = self.lines(prepared, max_width.map(|w| w.0), 0.0);
        let width = layout.lines.iter().map(|l| l.width).fold(0.0, f32::max);
        let height: f32 = layout.lines.iter().map(|l| l.height).sum();
        size(Points(width.ceil()), Points(height))
    }

    fn breaks_lines_greedily(&self) -> bool {
        true
    }

    fn layout(&self, prepared: &Prepared, size: Size<Points>) -> TextLayout {
        TextLayout(Arc::new(self.lines(
            prepared,
            Some(size.width.0),
            size.width.0,
        )))
    }

    fn attachments(&self, layout: &TextLayout) -> Vec<Option<Point<Points>>> {
        layout
            .downcast::<Layout>()
            .map(|l| l.attachments.clone())
            .unwrap_or_default()
    }
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x2E80..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFFEF
            | 0x20000..=0x3FFFF
    )
}

fn pieces(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_spaces = false;
    for c in text.chars() {
        if is_cjk(c) {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            out.push(c.to_string());
            in_spaces = false;
            continue;
        }
        if c.is_whitespace() {
            in_spaces = true;
        } else if in_spaces {
            out.push(std::mem::take(&mut current));
            in_spaces = false;
        }
        current.push(c);
    }
    if !current.is_empty() || out.is_empty() {
        out.push(current);
    }
    out
}

#[cfg(test)]
mod tests {
    use nsh_core::geometry::size;

    use super::*;

    fn text(s: &str) -> AttributedText {
        AttributedText {
            text: s.to_owned(),
            ..AttributedText::default()
        }
    }

    fn layout(s: &str, width: f32) -> Layout {
        let engine = MiniProgramTextEngine::new(ApproxMeasure);
        let prepared = engine.prepare(&text(s));
        let laid = engine.layout(&prepared, size(Points(width), Points(100.0)));
        laid.downcast::<Layout>().unwrap().clone()
    }

    #[test]
    fn pieces_break_after_spaces_and_around_cjk() {
        assert_eq!(pieces("hello  world"), ["hello  ", "world"]);
        assert_eq!(pieces("你好abc"), ["你", "好", "abc"]);
        assert_eq!(pieces(""), [""]);
    }

    #[test]
    fn lines_wrap_greedily_and_measure_their_widest() {
        let laid = layout("hello world", 60.0);
        let texts: Vec<_> = laid.lines.iter().map(Line::text).collect();
        assert_eq!(texts, ["hello", "world"]);
        assert_eq!(laid.lines[1].y, 14.0 * 1.2);
    }

    #[test]
    fn cjk_wraps_between_characters() {
        let laid = layout("你好世界", 30.0);
        let texts: Vec<_> = laid.lines.iter().map(Line::text).collect();
        assert_eq!(texts, ["你好", "世界"]);
    }
}
