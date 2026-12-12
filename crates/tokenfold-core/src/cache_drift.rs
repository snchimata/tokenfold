//! Read-only prompt-cache risk detection; never return prompt contents.

use serde_json::Value;

pub fn system_has_iso_date(system: &Value, expired: &dyn Fn() -> bool) -> bool {
    const MAX_SYSTEM_TEXT_BYTES: usize = 64 * 1024;
    // Scan complete text blocks so a truncated token cannot look like a date.
    if let Some(text) = system.as_str() {
        return text.len() <= MAX_SYSTEM_TEXT_BYTES && has_iso_date(text, expired);
    }
    let mut remaining = MAX_SYSTEM_TEXT_BYTES;
    for block in system.as_array().into_iter().flatten() {
        if expired() {
            return false;
        }
        if block["type"] != "text" {
            continue;
        }
        if let Some(text) = block["text"].as_str() {
            let Some(budget) = remaining.checked_sub(text.len()) else {
                return false;
            };
            remaining = budget;
            if has_iso_date(text, expired) {
                return true;
            }
        }
    }
    false
}

fn has_iso_date(text: &str, expired: &dyn Fn() -> bool) -> bool {
    let bytes = text.as_bytes();
    let identifier_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    let number = |digits: &[u8]| {
        digits.iter().try_fold(0_u16, |n, &b| {
            b.is_ascii_digit().then(|| n * 10 + u16::from(b - b'0'))
        })
    };
    for (start, date) in bytes.windows(10).enumerate() {
        if start.is_multiple_of(256) && expired() {
            return false;
        }
        if date[4] != b'-' || date[7] != b'-' {
            continue;
        }
        let (Some(year), Some(month), Some(day)) =
            (number(&date[..4]), number(&date[5..7]), number(&date[8..]))
        else {
            continue;
        };
        let last = match month {
            2 if year.is_multiple_of(4)
                && (!year.is_multiple_of(100) || year.is_multiple_of(400)) =>
            {
                29
            }
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            _ => continue,
        };
        if (1..=last).contains(&day)
            && !text
                .get(..start)
                .and_then(|prefix| prefix.chars().next_back())
                .is_some_and(identifier_char)
            && !text
                .get(start + 10..)
                .and_then(|suffix| suffix.chars().next())
                .is_some_and(identifier_char)
        {
            return !expired();
        }
    }
    false
}
