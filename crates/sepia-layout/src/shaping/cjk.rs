//! Keep spacing in the layout, never in the text indexed by reading anchors.
use parley::{BreakReason, Line, RangedBuilder, StyleProperty, TextWrapMode, WordBreak};
use unicode_segmentation::UnicodeSegmentation;

use crate::RunColorKind;

#[inline]
fn is_open(ch: char) -> bool {
    !ch.is_ascii()
        && matches!(
            ch,
            '（' | '〔' | '［' | '《' | '〈' | '【' | '「' | '『' | '“' | '‘'
        )
}

#[inline]
fn is_close(ch: char) -> bool {
    !ch.is_ascii()
        && matches!(
            ch,
            '）' | '〕'
                | '］'
                | '》'
                | '〉'
                | '】'
                | '」'
                | '』'
                | '”'
                | '’'
                | '，'
                | '。'
                | '、'
                | '：'
                | '；'
                | '！'
                | '？'
                | '·'
                | '…'
                | '—'
        )
}

#[inline]
pub(super) fn han(ch: char) -> bool {
    !ch.is_ascii()
        && matches!(
            ch as u32,
            0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff | 0x20000..=0x323af
        )
}

#[inline]
fn western(ch: char) -> bool {
    ch.is_ascii_alphanumeric()
        || (matches!(ch as u32, 0xc0..=0x24f | 0x1e00..=0x1eff) && ch.is_alphabetic())
}

#[inline]
fn needs_gap(a: char, b: char) -> bool {
    (han(a) && western(b)) || (western(a) && han(b))
}

pub(super) fn apply_boundaries(
    builder: &mut RangedBuilder<'_, RunColorKind>,
    text: &str,
    font_size: f32,
    paragraph_end: bool,
) {
    let body_end = text.trim_end_matches(is_close).len();
    let mut inside_pair = false;
    let mut pending_nowrap: Option<(usize, usize)> = None;
    let mut pairs = text.grapheme_indices(true).peekable();
    while let Some((start, left)) = pairs.next() {
        let Some(&(end, right)) = pairs.peek() else {
            break;
        };
        let a = left.chars().next().unwrap();
        let b = right.chars().next().unwrap();
        if a.is_whitespace() || b.is_whitespace() {
            inside_pair = false;
            if let Some((ns, ne)) = pending_nowrap.take() {
                builder.push(StyleProperty::TextWrapMode(TextWrapMode::NoWrap), ns..ne);
            }
            continue;
        }
        if paragraph_end && end + right.len() == body_end && han(a) && han(b) {
            // Keep the last two ideographs together, allowing BreakWord
            // to split them if the column is too narrow. Parley takes one
            // preceding code point as context, so include a whole variant.
            let from = if left.len() > a.len_utf8() {
                start
            } else {
                end
            };
            builder.push(StyleProperty::WordBreak(WordBreak::KeepAll), from..body_end);
        }
        // Parley checks the previous atom's wrap mode at a candidate break.
        // Keep emergency breaks available in punctuation longer than a column.
        inside_pair = !inside_pair && matches!(a, '…' | '—') && a == b;
        if inside_pair
            || (is_open(a) && !is_open(b))
            || (is_close(b) && !is_close(a))
            // Keep the first pair with preceding punctuation, but still
            // allow a break between pairs in a long run.
            || (matches!(b, '…' | '—') && !matches!(a, '…' | '—'))
        {
            match &mut pending_nowrap {
                Some((_, ne)) if *ne == start => *ne = end,
                Some((ns, ne)) => {
                    builder.push(StyleProperty::TextWrapMode(TextWrapMode::NoWrap), *ns..*ne);
                    pending_nowrap = Some((start, end));
                }
                None => pending_nowrap = Some((start, end)),
            }
        } else if let Some((ns, ne)) = pending_nowrap.take() {
            builder.push(StyleProperty::TextWrapMode(TextWrapMode::NoWrap), ns..ne);
        }
        if needs_gap(a, b) {
            // Charge 1/8 em to the preceding grapheme before measuring the line.
            builder.push(StyleProperty::LetterSpacing(font_size / 8.0), start..end);
        }
    }
    if let Some((ns, ne)) = pending_nowrap {
        builder.push(StyleProperty::TextWrapMode(TextWrapMode::NoWrap), ns..ne);
    }
}

// One shift per glyph in visual order. Never spread a grapheme, a Latin word
// or a dash/ellipsis pair. Leave final and explicitly broken lines ragged.
pub(super) fn justify(line: &Line<'_, RunColorKind>, text: &str, em: f32) -> Vec<f32> {
    let m = line.metrics();
    let mut spare =
        m.inline_max_coord - m.inline_min_coord - m.indent - m.advance + m.hanging_advance;
    // A gap charged before wrapping is not visible across two lines.
    let end = line.text_range().end;
    if let Some((a, b)) = text[..end]
        .chars()
        .next_back()
        .zip(text[end..].chars().next())
        && needs_gap(a, b)
    {
        spare += em / 8.0;
    }
    if spare <= 0.0
        || matches!(
            line.break_reason(),
            BreakReason::None | BreakReason::Explicit
        )
    {
        return Vec::new();
    }
    let mut shifts = Vec::new();
    let mut gaps = 0;
    let mut previous = None;
    for run in line.runs() {
        if run.is_rtl() {
            return Vec::new();
        }
        for cluster in run.visual_clusters() {
            let Some(ch) = text[cluster.text_range()].chars().next() else {
                continue;
            };
            if let Some(prev) = previous
                && !cluster.is_ligature_continuation()
                && (han(prev) || han(ch))
                && !is_open(prev)
                && !is_close(ch)
                && !ch.is_whitespace()
                && prev != '\u{fffc}'
                && ch != '\u{fffc}'
            {
                gaps += 1;
            }
            shifts.extend(cluster.glyphs().map(|_| gaps as f32));
            previous = Some(ch);
        }
    }
    // Prefer a short line to a huge gap before an unbreakable token.
    if gaps == 0 || spare > gaps as f32 * em * 0.5 {
        return Vec::new();
    }
    for shift in &mut shifts {
        *shift *= spare / gaps as f32;
    }
    shifts
}
