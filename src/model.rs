use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, FixedOffset, Local};
use serde::{Deserialize, Serialize};
use unicode_casefold::UnicodeCaseFold;

use crate::display::clean;

pub type Timestamp = DateTime<FixedOffset>;
pub const MISSING_TITLE: &str = "Title unavailable";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Period {
    pub id: String,
    pub name: String,
    pub source: String,
    pub context: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub request: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Assignment {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub title: String,
    pub score: String,
    pub date: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Category {
    pub name: String,
    pub weight: Option<f64>,
    pub points: Option<f64>,
    pub possible: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Share {
    pub mark: String,
    #[serde(alias = "count")]
    pub share: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Course {
    pub title: String,
    pub teacher: String,
    pub letter: String,
    pub percent: Option<f64>,
    pub assignments: Vec<Assignment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub categories: Option<Vec<Category>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub class_distribution: Option<Vec<Share>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Gradebook {
    pub period: String,
    pub period_id: String,
    pub periods: Vec<Period>,
    pub courses: Vec<Course>,
}

impl Gradebook {
    fn history_key(&self) -> String {
        if self.period_id.is_empty() {
            format!("label:{}", self.period)
        } else {
            self.period_id.clone()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub book: Gradebook,
    pub updated: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GradePoint {
    pub date: Timestamp,
    pub letter: String,
    pub percent: Option<f64>,
}

impl GradePoint {
    pub fn new(course: &Course, date: Timestamp) -> Self {
        Self {
            date,
            letter: course.letter.clone(),
            percent: course.percent,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub origin: String,
    pub username: String,
    pub profile: String,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gradebook: Option<Gradebook>,
    pub updated: Option<Timestamp>,
    pub period_books: BTreeMap<String, Snapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_period: Option<Period>,
    pub history: BTreeMap<String, BTreeMap<String, Vec<GradePoint>>>,
    pub status: String,
    pub problem: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

pub type BookView<'a> = (&'a Gradebook, Option<Timestamp>);

impl State {
    pub fn signed_in(&self) -> bool {
        !self.profile.is_empty()
    }

    pub fn snapshot(&self, id: Option<&str>) -> Option<BookView<'_>> {
        let current = self.gradebook.as_ref();
        if let Some(id) = id {
            if current.is_none_or(|book| book.period_id != id) {
                return self.period_books.get(id).map(|s| (&s.book, s.updated));
            }
        }
        current.map(|book| (book, self.updated))
    }

    pub fn selected(&self) -> Option<&Period> {
        let saved = self.selected_period.as_ref()?;
        if self
            .gradebook
            .as_ref()
            .is_some_and(|book| book.period_id == saved.id)
        {
            return None;
        }
        self.period_books.contains_key(&saved.id).then_some(saved)
    }

    pub fn selected_snapshot(&self) -> Option<BookView<'_>> {
        self.snapshot(self.selected().map(|period| period.id.as_str()))
    }

    pub fn normalize_portal_labels(&mut self) {
        let Some(current) = &mut self.gradebook else {
            return;
        };
        if self.method != "Portal" {
            return;
        }
        let mut labels = HashMap::new();
        for period in &mut current.periods {
            period.name = portal_mark_label(&period.name, &period.context).0;
            labels.insert(period.id.clone(), period.name.clone());
        }
        for book in
            std::iter::once(current).chain(self.period_books.values_mut().map(|s| &mut s.book))
        {
            if let Some(label) = labels.get(&book.period_id) {
                book.period = label.clone();
            }
        }
    }

    pub fn record_book(&mut self, mut book: Gradebook, period: Option<&Period>, now: Timestamp) {
        let matches_book = |prior: &Gradebook| {
            prior.history_key() == book.history_key()
                || (prior.period_id.is_empty() && prior.period == book.period)
        };
        let previous = self
            .snapshot(period.map(|p| p.id.as_str()))
            .filter(|(prior, _)| matches_book(prior))
            .map(|(prior, date)| (prior.courses.clone(), date));
        let history = self.history.entry(book.history_key()).or_default();
        if let Some((courses, date)) = &previous {
            let mut titles = HashMap::new();
            for course in courses {
                let key = course_key(course);
                if let Some(date) = date {
                    history
                        .entry(key.clone())
                        .or_insert_with(|| vec![GradePoint::new(course, *date)]);
                }
                for assignment in &course.assignments {
                    if !assignment.id.is_empty() && assignment.title != MISSING_TITLE {
                        titles.insert((key.clone(), assignment.id.as_str()), &assignment.title);
                    }
                }
            }
            for course in &mut book.courses {
                let key = course_key(course);
                for assignment in &mut course.assignments {
                    if assignment.title == MISSING_TITLE {
                        if let Some(title) = titles.get(&(key.clone(), assignment.id.as_str())) {
                            assignment.title.clone_from(title);
                        }
                    }
                }
            }
        }
        for course in &book.courses {
            let points = history.entry(course_key(course)).or_default();
            let point = GradePoint::new(course, now);
            if points
                .last()
                .is_none_or(|last| last.letter != point.letter || last.percent != point.percent)
            {
                points.push(point);
                let trim = points.len().saturating_sub(20);
                points.drain(..trim);
            }
        }
        if let Some(period) = period {
            self.period_books.insert(
                period.id.clone(),
                Snapshot {
                    book,
                    updated: Some(now),
                },
            );
        } else {
            let previous = self.gradebook.replace(book);
            let current = self.gradebook.as_ref().expect("gradebook was assigned");
            if let Some(prior) = previous {
                if !prior.period_id.is_empty()
                    && prior.period_id != current.period_id
                    && self
                        .selected_period
                        .as_ref()
                        .is_some_and(|p| p.id == prior.period_id)
                {
                    self.period_books.insert(
                        prior.period_id.clone(),
                        Snapshot {
                            book: prior,
                            updated: self.updated,
                        },
                    );
                }
            }
            self.period_books.remove(&current.period_id);
            self.updated = Some(now);
            self.status = "ready".into();
            self.problem.clear();
        }
    }

    pub fn history_for(&self, book: &Gradebook, course: &Course) -> Option<&[GradePoint]> {
        self.history
            .get(&book.history_key())?
            .get(&course_key(course))
            .map(Vec::as_slice)
    }
}

pub fn now() -> Timestamp {
    Local::now().fixed_offset()
}

pub fn course_key(course: &Course) -> String {
    // Match the legacy cache's JSON array spelling, including ASCII escapes.
    fn part(value: &str) -> String {
        let folded: String = clean(value).trim().case_fold().collect();
        let mut key = String::new();
        for char in serde_json::to_string(&folded)
            .expect("strings serialize")
            .chars()
        {
            if char.is_ascii() && !char.is_control() {
                key.push(char);
            } else {
                for unit in char.encode_utf16(&mut [0; 2]) {
                    use std::fmt::Write;
                    let _ = write!(key, "\\u{unit:04x}");
                }
            }
        }
        key
    }
    format!("[{}, {}]", part(&course.title), part(&course.teacher))
}

pub fn portal_mark_label(name: &str, context: &str) -> (String, String) {
    let parts: Vec<_> = context
        .split(|ch: char| ch == '/' || ch.is_whitespace())
        .filter(|part| !part.is_empty())
        .collect();
    if let [progress, semester] = &parts[..] {
        let progress = progress.to_ascii_uppercase();
        let semester = semester.to_ascii_uppercase();
        if let (Some(p), Some(s)) = (progress.strip_prefix('P'), semester.strip_prefix('S')) {
            if !p.is_empty()
                && !s.is_empty()
                && p.bytes().chain(s.bytes()).all(|b| b.is_ascii_digit())
            {
                let mark = name.trim().to_ascii_lowercase();
                if mark.eq_ignore_ascii_case(&progress) {
                    return (progress, String::new());
                }
                let season = match s {
                    "1" => "fall",
                    "2" => "spring",
                    _ => "",
                };
                if mark.eq_ignore_ascii_case(&semester)
                    || mark == format!("semester {s}")
                    || mark == format!("sem {s}")
                    || (!season.is_empty()
                        && (mark == season || mark == format!("{season} semester")))
                {
                    return (semester, String::new());
                }
            }
        }
    }
    (name.into(), context.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_saved_unicode_history_keys_and_legacy_share_counts() {
        let course: Course = serde_json::from_str(r#"{"title":"Á MATH ß","teacher":"Teacher","class_distribution":[{"mark":"A","count":70}]}"#).unwrap();
        assert_eq!(course_key(&course), r#"["\u00e1 math ss", "teacher"]"#);
        assert_eq!(course.class_distribution.unwrap()[0].share, 70.);
    }

    #[test]
    fn portal_period_labels_do_not_merge_separate_marks() {
        assert_eq!(portal_mark_label("Fall", "P3/S1"), ("S1".into(), "".into()));
        assert_eq!(portal_mark_label("P3", "P3/S1"), ("P3".into(), "".into()));
        assert_eq!(
            portal_mark_label("Fall", "Other"),
            ("Fall".into(), "Other".into())
        );
    }

    #[test]
    fn pinned_current_is_archived_when_the_active_period_changes() {
        let mut state = State {
            selected_period: Some(Period {
                id: "s1".into(),
                ..Period::default()
            }),
            gradebook: Some(Gradebook {
                period_id: "s1".into(),
                ..Gradebook::default()
            }),
            updated: Some(now()),
            ..State::default()
        };
        state.record_book(
            Gradebook {
                period_id: "p4".into(),
                ..Gradebook::default()
            },
            None,
            now(),
        );
        assert_eq!(state.selected_snapshot().unwrap().0.period_id, "s1");
    }
}
