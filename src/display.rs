use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::model::{Course, Timestamp};

pub fn clean(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\u{00ad}'
            | '\u{061c}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect()
}

pub fn width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

pub fn clip(text: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    let text = clean(text);
    if width(&text) <= limit {
        return text;
    }
    let mut remaining = limit - 1;
    let prefix: String = text
        .chars()
        .take_while(|c| {
            let w = c.width().unwrap_or(0);
            if let Some(left) = remaining.checked_sub(w) {
                remaining = left;
                true
            } else {
                false
            }
        })
        .collect();
    format!("{}…", prefix.trim_end())
}

pub fn padded(text: &str, limit: usize) -> String {
    let text = clip(text, limit);
    let spaces = " ".repeat(limit.saturating_sub(width(&text)));
    format!("{text}{spaces}")
}

pub fn wrap(text: &str, limit: usize) -> Vec<String> {
    let text = clean(text);
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    for word in text.split_whitespace() {
        let word_width = width(word);
        if !line.is_empty() && used + word_width < limit {
            line.push(' ');
            line.push_str(word);
            used += word_width + 1;
            continue;
        }
        if !line.is_empty() {
            lines.push(std::mem::take(&mut line));
            used = 0;
        }
        for char in word.chars() {
            let cells = char.width().unwrap_or(0);
            if !line.is_empty() && used + cells > limit {
                lines.push(std::mem::take(&mut line));
                used = 0;
            }
            line.push(char);
            used += cells;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

pub fn percent(value: Option<f64>) -> String {
    value
        .map(|value| {
            let number = format!("{value:.2}");
            format!("{}%", number.trim_end_matches('0').trim_end_matches('.'))
        })
        .unwrap_or_default()
}

pub fn grade(letter: &str, score: Option<f64>) -> String {
    let letter = clean(letter);
    let score = percent(score);
    match (letter.is_empty(), score.is_empty()) {
        (true, true) => "—".into(),
        (true, false) => score,
        (false, true) => letter,
        (false, false) => format!("{letter} {score}"),
    }
}

pub fn course_grade(course: &Course) -> String {
    grade(&course.letter, course.percent)
}

pub fn updated(date: Option<Timestamp>) -> String {
    date.map(|d| d.format("Updated %b %d, %H:%M").to_string())
        .unwrap_or_default()
}

pub fn points_text(points: Option<f64>, possible: Option<f64>) -> String {
    match (points, possible) {
        (Some(earned), Some(total)) => {
            format!("{} / {}", general_number(earned), general_number(total))
        }
        (None, Some(total)) => format!("{} points possible", general_number(total)),
        (Some(earned), None) => general_number(earned),
        (None, None) => String::new(),
    }
}

fn general_number(value: f64) -> String {
    let scientific = format!("{value:.5e}");
    let Some((mantissa, exponent)) = scientific.split_once('e') else {
        return scientific;
    };
    let exponent = exponent.parse::<i32>().expect("formatted exponent");
    if (-4..6).contains(&exponent) {
        let precision = (5 - exponent) as usize;
        let fixed = format!("{value:.precision$}");
        if precision == 0 {
            fixed
        } else {
            fixed.trim_end_matches('0').trim_end_matches('.').into()
        }
    } else {
        format!(
            "{}e{exponent:+03}",
            mantissa.trim_end_matches('0').trim_end_matches('.')
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scores_keep_the_previous_significant_digit_format() {
        assert_eq!(points_text(Some(31.5000008), Some(33.)), "31.5 / 33");
        assert_eq!(
            points_text(Some(999999.6), Some(0.0000123456)),
            "1e+06 / 1.23456e-05"
        );
    }
}
