//! Char-count elision on the monospace advance (iced 0.14 text has no
//! ellipsis). Advance ≈ 0.6 × font px (JetBrains Mono 600/1000 em).

pub const ADVANCE_EM: f32 = 0.6;

/// Max characters that fit in `width` px at `font_px`.
pub fn fit_chars(width: f32, font_px: f32) -> usize {
    if font_px <= 0.0 { return 0; }
    (width / (font_px * ADVANCE_EM)).floor().max(0.0) as usize
}

pub fn elide_right(text: &str, width: f32, font_px: f32) -> String {
    let max = fit_chars(width, font_px);
    let n = text.chars().count();
    if n <= max { return text.to_owned(); }
    if max == 0 { return String::new(); }
    let mut s: String = text.chars().take(max - 1).collect();
    s.push('…');
    s
}

pub fn elide_left(text: &str, width: f32, font_px: f32) -> String {
    let max = fit_chars(width, font_px);
    let n = text.chars().count();
    if n <= max { return text.to_owned(); }
    if max == 0 { return String::new(); }
    let tail: String = text.chars().skip(n - (max - 1)).collect();
    format!("…{tail}")
}

pub fn elide_middle(text: &str, width: f32, font_px: f32) -> String {
    let max = fit_chars(width, font_px);
    let n = text.chars().count();
    if n <= max { return text.to_owned(); }
    if max < 3 { return elide_right(text, width, font_px); }
    let keep = max - 1;
    let head = keep.div_ceil(2);
    let tail = keep - head;
    let h: String = text.chars().take(head).collect();
    let t: String = text.chars().skip(n - tail).collect();
    format!("{h}…{t}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elision() {
        // 10 px font → 6 px advance → 5 chars in 30 px
        assert_eq!(elide_right("abcdefgh", 30.0, 10.0), "abcd…");
        assert_eq!(elide_left("abcdefgh", 30.0, 10.0), "…efgh");
        assert_eq!(elide_middle("abcdefgh", 30.0, 10.0), "ab…gh");
        assert_eq!(elide_right("abc", 30.0, 10.0), "abc");
    }
}
