//! Char-count elision on the monospace advance (iced 0.14 text has no
//! built-in ellipsis). Advance ≈ 0.6 × font px (JetBrains Mono 600/1000 em).

pub const ADVANCE_EM: f32 = 0.6;

/// Monospace character advance in logical px for `font_px`.
pub fn char_width(font_px: f32) -> f32 {
    if !font_px.is_finite() || font_px <= 0.0 {
        return 0.0;
    }
    font_px * ADVANCE_EM
}

/// Estimated rendered width in logical px of a single-line monospace string.
pub fn measure_width(text: &str, font_px: f32) -> f32 {
    text.chars().count() as f32 * char_width(font_px)
}

/// Max characters that fit in `width` px at `font_px`.
pub fn fit_chars(width: f32, font_px: f32) -> usize {
    if !width.is_finite() || !font_px.is_finite() || width <= 0.0 || font_px <= 0.0 {
        return 0;
    }
    (width / (font_px * ADVANCE_EM)).floor().max(0.0) as usize
}

/// Truncate from the right with trailing `…` if `text` exceeds `width`.
pub fn elide_right(text: &str, width: f32, font_px: f32) -> String {
    let max = fit_chars(width, font_px);
    let n = text.chars().count();
    if n <= max {
        return text.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    if max == 1 {
        return "…".to_owned();
    }
    let mut s: String = text.chars().take(max - 1).collect();
    s.push('…');
    s
}

/// Truncate from the left with leading `…` (used for project paths/basenames).
pub fn elide_left(text: &str, width: f32, font_px: f32) -> String {
    let max = fit_chars(width, font_px);
    let n = text.chars().count();
    if n <= max {
        return text.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    if max == 1 {
        return "…".to_owned();
    }
    let tail: String = text.chars().skip(n - (max - 1)).collect();
    format!("…{tail}")
}

/// Truncate the middle with `…` (used for `cwd` and `project · model` lines).
pub fn elide_middle(text: &str, width: f32, font_px: f32) -> String {
    let max = fit_chars(width, font_px);
    let n = text.chars().count();
    if n <= max {
        return text.to_owned();
    }
    if max < 3 {
        return elide_right(text, width, font_px);
    }
    let keep = max - 1;
    let head = keep.div_ceil(2);
    let tail = keep - head;
    let h: String = text.chars().take(head).collect();
    let t: String = text.chars().skip(n - tail).collect();
    format!("{h}…{t}")
}

/// Clamp multi-line text to at most `max_lines` wrapped lines of `width` px,
/// eliding the final line with `…` if text overflows.
pub fn elide_lines(text: &str, width: f32, font_px: f32, max_lines: usize) -> String {
    if max_lines == 0 {
        return String::new();
    }
    if max_lines == 1 {
        let single = text.replace(['\r', '\n'], " ");
        return elide_right(&single, width, font_px);
    }
    let cols = fit_chars(width, font_px);
    if cols == 0 {
        return String::new();
    }
    let mut lines: Vec<String> = Vec::with_capacity(max_lines);
    let mut truncated = false;
    for raw_line in text.split('\n') {
        let raw_line = raw_line.trim_end_matches('\r');
        if raw_line.is_empty() {
            if lines.len() < max_lines {
                lines.push(String::new());
            } else {
                truncated = true;
                break;
            }
            continue;
        }
        let mut cur = String::new();
        let mut cur_len = 0usize;
        for word in raw_line.split_whitespace() {
            let wlen = word.chars().count();
            if cur_len == 0 {
                if wlen <= cols {
                    cur.push_str(word);
                    cur_len = wlen;
                } else {
                    // Break overly long word across lines.
                    let mut chars = word.chars().peekable();
                    while chars.peek().is_some() {
                        if lines.len() == max_lines {
                            truncated = true;
                            break;
                        }
                        let chunk: String = chars.by_ref().take(cols).collect();
                        if chars.peek().is_some() {
                            lines.push(chunk);
                        } else {
                            cur_len = chunk.chars().count();
                            cur = chunk;
                        }
                    }
                    if truncated {
                        break;
                    }
                }
            } else if cur_len + 1 + wlen <= cols {
                cur.push(' ');
                cur.push_str(word);
                cur_len += 1 + wlen;
            } else {
                lines.push(std::mem::take(&mut cur));
                if lines.len() == max_lines {
                    truncated = true;
                    break;
                }
                if wlen <= cols {
                    cur.push_str(word);
                    cur_len = wlen;
                } else {
                    lines.push(word.chars().take(cols).collect());
                    cur_len = 0;
                    if lines.len() == max_lines {
                        truncated = true;
                        break;
                    }
                }
            }
        }
        if truncated {
            break;
        }
        if !cur.is_empty() {
            if lines.len() < max_lines {
                lines.push(cur);
            } else {
                truncated = true;
                break;
            }
        }
    }
    if truncated
        && let Some(last) = lines.last_mut()
    {
        if cols == 1 {
            *last = "…".to_owned();
        } else {
            let mut trimmed: String = last.chars().take(cols - 1).collect();
            while trimmed.ends_with(' ') {
                trimmed.pop();
            }
            trimmed.push('…');
            *last = trimmed;
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elision_basic() {
        // 10 px font → 6 px advance → 5 chars in 30 px
        assert_eq!(elide_right("abcdefgh", 30.0, 10.0), "abcd…");
        assert_eq!(elide_left("abcdefgh", 30.0, 10.0), "…efgh");
        assert_eq!(elide_middle("abcdefgh", 30.0, 10.0), "ab…gh");
        assert_eq!(elide_right("abc", 30.0, 10.0), "abc");
    }

    #[test]
    fn elision_edge_cases_and_unicode() {
        assert_eq!(fit_chars(f32::NAN, 10.0), 0);
        assert_eq!(fit_chars(-50.0, 10.0), 0);
        assert_eq!(fit_chars(100.0, 0.0), 0);
        assert_eq!(elide_right("abcdef", 0.0, 10.0), "");
        assert_eq!(elide_right("abcdef", 6.0, 10.0), "…");
        assert_eq!(elide_left("abcdef", 6.0, 10.0), "…");
        assert_eq!(elide_middle("abcdef", 12.0, 10.0), "a…");
        assert_eq!(elide_middle("abcdef", 18.0, 10.0), "a…f");
        // Multi-byte UTF-8 safety
        assert_eq!(elide_right("● Claude → opus · test", 60.0, 10.0), "● Claude …");
        assert_eq!(elide_left("~/Projects/infomarchy-rust", 72.0, 10.0), "…marchy-rust");
        assert_eq!(elide_middle("~/Projects/infomarchy-rust", 72.0, 10.0), "~/Proj…-rust");
    }

    #[test]
    fn elide_lines_wraps_and_clamps() {
        // 60 px at 10 px font = 10 chars/line
        let out = elide_lines("one two three four five six", 60.0, 10.0, 2);
        let parts: Vec<&str> = out.lines().collect();
        assert_eq!(parts.len(), 2);
        assert!(parts[1].ends_with('…'));
        assert!(parts.iter().all(|l| l.chars().count() <= 10));
    }
}
