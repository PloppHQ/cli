//! Text from a bundle, a host or the user as it may be shown.

/// Longest description the user can give an app.
pub const MAX_DESCRIPTION_CHARS: usize = 500;
/// Longest app name that is shown.
pub const MAX_NAME_CHARS: usize = 60;

/// Text from a bundle as one plain line of at most `max` characters: line breaks, tabs and other
/// control characters become spaces, characters that change the reading direction or have no width
/// are removed, runs of spaces become one, and a cut text ends with "…".
pub fn plain_line(text: &str, max: usize) -> String {
    let hidden = |c: char| matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}');
    let spaced: String = text.chars().filter(|c| !hidden(*c)).map(|c| if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') { ' ' } else { c }).collect();
    let line = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= max {
        return line;
    }
    let cut: String = line.chars().take(max.saturating_sub(1)).collect();
    format!("{}…", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_line_makes_one_short_line_of_text_from_a_bundle() {
        assert_eq!(plain_line("Save CSV exports", 120), "Save CSV exports");
        assert_eq!(plain_line("  Save\r\n\texports\u{2028}now\u{0007} ", 120), "Save exports now");
        // Characters that turn the reading direction or have no width could hide or reorder words.
        assert_eq!(plain_line("safe\u{202E}txt.exe\u{200B}\u{2066}!\u{FEFF}", 120), "safetxt.exe!");
        assert_eq!(plain_line(&"x".repeat(200), 120).chars().count(), 120);
        assert!(plain_line(&"x".repeat(200), 120).ends_with("x…"));
        assert_eq!(plain_line("ab cd ef", 6), "ab cd…");
        assert_eq!(plain_line("äöü€", 4), "äöü€", "characters are counted, not bytes");
        assert_eq!(plain_line("\n\n", 10), "");
    }
}
