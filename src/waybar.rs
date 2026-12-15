use std::{
    io::{self, Write},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::{
    display::{clean, clip, course_grade, percent, updated, width},
    error::Result,
    model::{Course, State},
    store::Store,
};

const BAR_WIDTH: usize = 18;
const BAR_SECONDS: u64 = 5;

fn bar_label(courses: &[Course], seconds: u64) -> String {
    if courses.is_empty() {
        return "Grades".into();
    }
    let course = &courses[(seconds / BAR_SECONDS % courses.len() as u64) as usize];
    let percent = percent(course.percent);
    let mark = clip(
        &if percent.is_empty() {
            course_grade(course)
        } else {
            percent
        },
        8,
    );
    let title = clean(&course.title)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let title = if title.is_empty() { "Course" } else { &title };
    let title = clip(title, BAR_WIDTH - width(&mark) - 1);
    format!(
        "{title}{}{mark}",
        " ".repeat(BAR_WIDTH - width(&title) - width(&mark))
    )
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn json_line(text: &str, class: &str, tooltip: &str) -> String {
    format!(
        "{{\"text\": {}, \"class\": {}, \"tooltip\": {}}}",
        serde_json::Value::String(escape(text)),
        serde_json::Value::String(class.into()),
        serde_json::Value::String(escape(tooltip)),
    )
}

fn render(state: State, seconds: u64) -> String {
    if !state.signed_in() {
        return json_line("Grades", "setup", "Click to connect StudentVUE");
    }
    let snapshot = state.selected_snapshot();
    let courses = snapshot
        .map(|(book, _)| book.courses.as_slice())
        .unwrap_or_default();
    let class = if state.status.is_empty() {
        "ready"
    } else {
        &state.status
    };
    let label = if class == "rejected" {
        "Grades · Sign in".into()
    } else {
        bar_label(courses, seconds)
    };
    let period = snapshot
        .map(|(book, _)| clean(&book.period))
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "StudentVUE".into());
    let mut lines = vec![period];
    lines.extend(
        courses
            .iter()
            .map(|c| format!("{}  {}", clean(&c.title), course_grade(c))),
    );
    lines.push(updated(snapshot.and_then(|(_, date)| date)));
    lines.push(clean(&state.problem));
    json_line(
        &label,
        class,
        &lines
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

pub fn run(store: &Store, watch: bool) -> Result<()> {
    let mut out = io::stdout().lock();
    loop {
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let payload = store
            .read()
            .map(|state| render(state, seconds))
            .unwrap_or_else(|_| {
                json_line(
                    "Grades · Cached",
                    "stale",
                    "Could not read the local grade cache",
                )
            });
        if let Err(error) = writeln!(out, "{payload}").and_then(|()| out.flush()) {
            return if error.kind() == io::ErrorKind::BrokenPipe {
                Ok(())
            } else {
                Err(error.into())
            };
        }
        if !watch {
            return Ok(());
        }
        thread::sleep(Duration::from_secs(BAR_SECONDS));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Gradebook, Period, Snapshot};

    #[test]
    fn matches_legacy_waybar_json_and_respects_selected_period() {
        let mut state = State {
            profile: "test".into(),
            status: "ready".into(),
            ..State::default()
        };
        state.selected_period = Some(Period {
            id: "s1".into(),
            ..Period::default()
        });
        let course = Course {
            title: "Math & Science".into(),
            letter: "A".into(),
            percent: Some(90.5),
            ..Course::default()
        };
        state.period_books.insert(
            "s1".into(),
            Snapshot {
                book: Gradebook {
                    period: "S1".into(),
                    courses: vec![course],
                    ..Gradebook::default()
                },
                updated: None,
            },
        );
        assert_eq!(
            render(state, 0),
            r#"{"text": "Math &amp; Scie… 90.5%", "class": "ready", "tooltip": "S1\nMath &amp; Science  A 90.5%"}"#
        );
    }

    #[test]
    fn rotates_every_five_seconds_with_a_fixed_width() {
        let courses = [
            Course {
                title: "漢字漢字漢字漢字漢字漢字".into(),
                percent: Some(97.24),
                ..Course::default()
            },
            Course {
                title: "Math".into(),
                letter: "B".into(),
                ..Course::default()
            },
        ];
        let first = bar_label(&courses, 0);
        assert_eq!(width(&first), BAR_WIDTH);
        assert!(first.ends_with("97.24%"));
        assert!(bar_label(&courses, 5).starts_with("Math"));
        assert_eq!(bar_label(&courses, 10), first);
    }
}
