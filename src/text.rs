//! Text for the terminal.

/// Longest message the CLI prints from Plopp or a bundle.
pub const MAX_MESSAGE_CHARS: usize = 2000;

/// Text from Plopp or a bundle as one plain line: control characters and characters that change the
/// reading direction cannot reach the terminal. `error.message` can hold the user's own path text.
pub fn plain(text: &str) -> String {
    plopp_kit::plain_line(text, MAX_MESSAGE_CHARS)
}

/// "just now", "5 minutes ago", "3 days ago" … for a Unix time `then`, seen at `now`.
pub fn time_ago(then: i64, now: i64) -> String {
    let s = (now - then).max(0);
    let (n, unit) = match s {
        0..=59 => return "just now".into(),
        60..=3599 => (s / 60, "minute"),
        3600..=86_399 => (s / 3600, "hour"),
        86_400..=2_591_999 => (s / 86_400, "day"),
        2_592_000..=31_535_999 => (s / 2_592_000, "month"),
        _ => (s / 31_536_000, "year"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_removes_control_and_direction_characters() {
        assert_eq!(plain("no app \"a\u{1b}[31mred\nx\u{202e}cba\" here"), "no app \"a [31mred xcba\" here");
        assert_eq!(plain("\u{7}bell\tand\r\nlines"), "bell and lines");
    }

    #[test]
    fn time_ago_counts_in_whole_units() {
        let now = 1_000_000_000;
        assert_eq!(time_ago(now - 5, now), "just now");
        assert_eq!(time_ago(now + 30, now), "just now", "a time in the future (clock change)");
        assert_eq!(time_ago(now - 60, now), "1 minute ago");
        assert_eq!(time_ago(now - 7200, now), "2 hours ago");
        assert_eq!(time_ago(now - 86_400 * 3, now), "3 days ago");
        assert_eq!(time_ago(now - 86_400 * 65, now), "2 months ago");
        assert_eq!(time_ago(now - 86_400 * 800, now), "2 years ago");
    }
}
