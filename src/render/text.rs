//! 内嵌字体、彩色 Emoji、统一文本测量与有界换行模块，基于 `nuono-canvas`（`cosmic-text`）。

use std::cell::RefCell;
use std::sync::LazyLock;

use nuono_canvas::{Canvas, Color, FontBook, FontWeight, TextContext, TextOverflow, TextStyle};
use unicode_segmentation::UnicodeSegmentation;

use super::limits::MAX_TEXT_CHARS;

/// 字体样式角色，区分正文常规体与标题粗体。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FontRole {
    Regular,
    Bold,
}

pub(super) const FONT: FontRole = FontRole::Regular;
pub(super) const BOLD: FontRole = FontRole::Bold;

const REGULAR_BYTES: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/fonts/NotoSansSC-Regular.otf"
));
const BOLD_BYTES: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/fonts/NotoSansSC-Bold.otf"
));
const EMOJI_BYTES: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/fonts/NotoColorEmoji.ttf"
));

const MAX_CLUSTER_SCALARS: usize = 32;

static TEXT_FONTS: LazyLock<FontBook> = LazyLock::new(|| {
    let mut book = FontBook::new();
    book.load_bytes(REGULAR_BYTES);
    book.load_bytes(BOLD_BYTES);
    book.load_bytes(EMOJI_BYTES);
    book
});

thread_local! {
    static MEASURE_CTX: RefCell<TextContext> = RefCell::new(TEXT_FONTS.create_context());
}

fn style_for(font: FontRole, size: f32, color: Color) -> TextStyle {
    let weight = match font {
        FontRole::Regular => FontWeight::Regular,
        FontRole::Bold => FontWeight::Bold,
    };
    TextStyle::new(size, color)
        .line_height(size)
        .weight(weight)
        .overflow(TextOverflow::NoWrap)
}

/// 在 Unicode 标量预算内返回不可拆分的显示单元。
///
/// 超过预算的字素簇会被整体剔除，不会从 ZWJ、肤色修饰符、国旗或按键序列中间截断。
pub(super) fn units(text: &str, max_chars: usize) -> (Vec<String>, bool) {
    let end = text
        .char_indices()
        .take(max_chars.saturating_add(1))
        .last()
        .map_or(0, |(offset, ch)| offset + ch.len_utf8());
    let bounded = &text[..end];
    let mut result = Vec::new();
    let mut used = 0usize;
    for unit in bounded.graphemes(true) {
        let count = unit
            .chars()
            .take(max_chars.saturating_sub(used).saturating_add(1))
            .count();
        if count > max_chars.saturating_sub(used) || count > MAX_CLUSTER_SCALARS {
            return (result, true);
        }
        used += count;
        let visible = clean_unit(unit);
        if !visible.is_empty() {
            result.push(visible);
        }
    }
    (result, end < text.len())
}

fn clean_unit(unit: &str) -> String {
    if is_emoji_sequence(unit) {
        return unit.to_owned();
    }
    unit.chars().filter_map(visible_character).collect()
}

fn is_emoji_sequence(unit: &str) -> bool {
    let Some(first) = unit.chars().next() else {
        return false;
    };
    if unit.contains('\u{fe0e}') {
        return false;
    }
    if first.is_ascii() {
        return unit.contains('\u{20e3}');
    }
    if unit.contains('\u{200d}') || unit.contains('\u{fe0f}') {
        return true;
    }
    matches!(
        first as u32,
        0x1F1E6..=0x1F1FF | 0x1F300..=0x1FAFF | 0x2600..=0x27BF | 0x2300..=0x23FF
    )
}

fn visible_character(character: char) -> Option<char> {
    match character {
        '\r' | '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{fe0e}' | '\u{fe0f}' => None,
        '\t' => Some(' '),
        '\n' => Some('\n'),
        character if character.is_control() => None,
        // Unicode 非字符区间统一替换为占位方块。
        character if is_noncharacter(character) => Some('□'),
        character => Some(character),
    }
}

fn is_noncharacter(ch: char) -> bool {
    let cp = ch as u32;
    (0xFDD0..=0xFDEF).contains(&cp) || (cp & 0xFFFE) == 0xFFFE
}

fn sanitize_single_line(text: &str) -> String {
    let (units, _) = self::units(text, MAX_TEXT_CHARS);
    let mut out = String::new();
    for unit in units {
        if unit != "\n" {
            out.push_str(&unit);
        }
    }
    out
}

pub(super) fn width(font: &FontRole, text: &str, size: f32) -> f32 {
    if !size.is_finite() || size <= 0.0 || text.is_empty() {
        return 0.0;
    }
    let cleaned = sanitize_single_line(text);
    if cleaned.is_empty() {
        return 0.0;
    }
    let style = style_for(*font, size, Color::BLACK);
    MEASURE_CTX.with(|ctx| ctx.borrow_mut().measure(&cleaned, &style).width)
}

pub(super) fn draw(
    canvas: &mut Canvas,
    font: &FontRole,
    text: &str,
    x: u32,
    y: u32,
    size: f32,
    color: [u8; 3],
) {
    if !size.is_finite() || size <= 0.0 || text.is_empty() {
        return;
    }
    let cleaned = sanitize_single_line(text);
    if cleaned.is_empty() {
        return;
    }
    let style = style_for(*font, size, Color::from(color));
    canvas.draw_text(&TEXT_FONTS, &cleaned, x as f32, y as f32, &style);
}

pub(super) fn text_width(text: &str, size: f32) -> f32 {
    self::width(&FONT, text, size)
}

pub(super) fn draw_text(
    canvas: &mut Canvas,
    text: &str,
    x: u32,
    y: u32,
    size: f32,
    color: [u8; 3],
) {
    self::draw(canvas, &FONT, text, x, y, size, color);
}

pub(super) fn ellipsize(text: &str, size: f32, max_width: u32) -> String {
    let (mut units, truncated) = self::units(text, 256);
    for unit in &mut units {
        if unit == "\n" {
            *unit = " ".into();
        }
    }
    let mut result = units.concat();
    if !truncated && text_width(&result, size) <= max_width as f32 {
        return result;
    }
    let suffix = "…";
    while !units.is_empty() && text_width(&(result.clone() + suffix), size) > max_width as f32 {
        units.pop();
        result = units.concat();
    }
    if text_width(suffix, size) <= max_width as f32 {
        result.push_str(suffix);
    }
    result
}

pub(super) fn wrap_text(
    text: &str,
    size: f32,
    max_width: u32,
    max_lines: usize,
) -> (Vec<String>, bool) {
    let (units, mut truncated) = self::units(text, MAX_TEXT_CHARS);
    let bounded = units.concat();
    let mut lines = Vec::new();
    let paragraphs = bounded.split('\n').collect::<Vec<_>>();
    for (paragraph_index, paragraph) in paragraphs.iter().enumerate() {
        let mut current = String::new();
        for token in tokens(paragraph) {
            if !current.is_empty()
                && text_width(&(current.clone() + &token), size) > max_width as f32
            {
                lines.push(current.trim_end().to_owned());
                current.clear();
                if lines.len() >= max_lines {
                    truncated = true;
                    break;
                }
            }
            for unit in token.graphemes(true) {
                if current.is_empty() && unit.chars().all(char::is_whitespace) {
                    continue;
                }
                let previous_len = current.len();
                current.push_str(unit);
                if text_width(&current, size) > max_width as f32 {
                    current.truncate(previous_len);
                    if !current.is_empty() {
                        lines.push(std::mem::take(&mut current));
                    }
                    if lines.len() >= max_lines {
                        truncated = true;
                        break;
                    }
                    current.push_str(unit);
                }
            }
            if lines.len() >= max_lines {
                break;
            }
        }
        if lines.len() >= max_lines {
            break;
        }
        if !current.is_empty() || paragraph.is_empty() {
            lines.push(current.trim_end().to_owned());
        }
        if lines.len() >= max_lines && paragraph_index + 1 < paragraphs.len() {
            truncated = true;
            break;
        }
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    if truncated && let Some(last) = lines.last_mut() {
        *last = ellipsize(&(last.clone() + "…"), size, max_width);
    }
    (lines, truncated)
}

fn tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut word = String::new();
    for unit in text.graphemes(true) {
        if unit.is_ascii() && !unit.chars().any(char::is_whitespace) {
            word.push_str(unit);
        } else {
            if !word.is_empty() {
                tokens.push(std::mem::take(&mut word));
            }
            tokens.push(unit.to_string());
        }
    }
    if !word.is_empty() {
        tokens.push(word);
    }
    tokens
}

pub(super) fn avatar_initial(author: &str, fallback: &str) -> String {
    self::units(author, 256)
        .0
        .into_iter()
        .find(|unit| !unit.chars().all(char::is_whitespace))
        .unwrap_or_else(|| fallback.to_string())
}

pub(super) fn clip_font(font: &FontRole, text: &str, size: f32, max_width: u32) -> String {
    let (mut units, truncated) = self::units(text, 256);
    for unit in &mut units {
        if unit == "\n" {
            *unit = " ".into();
        }
    }
    let mut result = units.concat();
    if !truncated && width(font, &result, size) <= max_width as f32 {
        return result;
    }
    while !units.is_empty() && width(font, &(result.clone() + "…"), size) > max_width as f32 {
        units.pop();
        result = units.concat();
    }
    if width(font, "…", size) <= max_width as f32 {
        result.push('…');
    }
    result
}

pub(super) fn wrap_font(
    font: &FontRole,
    text: &str,
    size: f32,
    max_width: u32,
    max_lines: usize,
) -> Vec<String> {
    if max_lines == 0 {
        return Vec::new();
    }
    let (bounded, mut truncated) = self::units(text, MAX_TEXT_CHARS);
    let mut lines = Vec::new();
    let mut line = String::new();
    for (index, unit) in bounded.iter().enumerate() {
        if unit == "\n"
            || (!line.is_empty() && width(font, &(line.clone() + unit), size) > max_width as f32)
        {
            if !line.trim().is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            if lines.len() >= max_lines {
                truncated |= index + 1 < bounded.len() || unit != "\n";
                break;
            }
        }
        if unit != "\n" && !(line.is_empty() && unit.chars().all(char::is_whitespace)) {
            line.push_str(unit);
        }
    }
    if lines.len() < max_lines && !line.trim().is_empty() {
        lines.push(line);
    }
    if truncated && let Some(last) = lines.last_mut() {
        *last = clip_font(font, &(last.clone() + "…"), size, max_width);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_emoji_sequences_keep_one_unit_and_positive_width() {
        for emoji in ["🌙", "❤️", "👍🏽", "🇨🇳", "👩‍💻", "👨‍👩‍👧‍👦", "1️⃣"]
        {
            assert_eq!(units(emoji, 32), (vec![emoji.to_string()], false));
            let w = width(&FONT, emoji, 26.0);
            assert!(w > 10.0 && w <= 40.0, "unexpected width {w} for {emoji}");
        }
    }

    #[test]
    fn grapheme_budget_and_control_cleanup_never_split_sequences() {
        assert_eq!(units("A👍🏽B", 2), (vec!["A".into()], true));
        assert_eq!(units("A👍🏽B", 3), (vec!["A".into(), "👍🏽".into()], true));
        assert_eq!(
            units("A👍🏽B", 4),
            (vec!["A".into(), "👍🏽".into(), "B".into()], false)
        );
        assert_eq!(
            units("a\t\r\nb\0", 20),
            (vec!["a".into(), " ".into(), "\n".into(), "b".into()], false)
        );
        assert_eq!(units("\u{10ffff}", 1), (vec!["□".into()], false));
        let long = format!("🌙{}", "\u{0301}".repeat(80));
        assert!(units(&long, 32).0.is_empty());
        let huge_cluster = format!("A{}", "\u{0301}".repeat(1_000_000));
        assert_eq!(units(&huge_cluster, 32), (Vec::<String>::new(), true));
        assert_eq!(width(&FONT, &huge_cluster, 26.0), 0.0);
    }

    #[test]
    fn drawing_uses_measured_runs_and_retains_color_without_system_fonts() {
        let mut canvas = Canvas::new(200, 60, Color::BLACK).unwrap();
        let measured = width(&FONT, "A🌙V", 32.0);
        assert!(measured > 40.0);
        draw(&mut canvas, &FONT, "A🌙V", 4, 4, 32.0, [255, 255, 255]);
        let rgba = canvas.to_rgba8();
        let colored = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]) > 30)
            .count();
        assert!(
            colored > 40,
            "彩色 Emoji 必须绘制彩色像素，实际彩色像素数: {colored}"
        );
    }
}
