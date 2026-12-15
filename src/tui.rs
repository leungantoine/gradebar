use std::{
    collections::{HashMap, VecDeque},
    io::{self, Stdout, Write},
};

use crossterm::{
    QueueableCommand,
    cursor::{Hide, MoveTo, Show},
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    style::{Attribute, Color, Print, SetAttribute, SetForegroundColor},
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};

use crate::{
    app::{App, final_calculator},
    display::{
        clean, clip, course_grade, grade, padded, percent, points_text, updated, width, wrap,
    },
    error::{Result, message},
    model::{
        Course, GradePoint, Gradebook, MISSING_TITLE, Period, State, course_key, portal_mark_label,
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Courses,
    Detail,
    Periods,
    ComparePeriods,
    Compare,
    History,
    Help,
}

impl View {
    fn help(self) -> &'static str {
        match self {
            Self::Courses => "↑↓ Enter  T Terms  C Compare  H Hist  ? Help",
            Self::Detail => "↑↓ Scroll  Esc Back  F Final  H History",
            Self::History => "↑↓ Scroll  Esc Back",
            Self::Compare => "↑↓ Scroll  Esc Back  C Compare",
            Self::Periods => "↑↓ Select  Enter Open  Esc Back",
            Self::ComparePeriods => "↑↓ Select  Enter Compare  Esc Back",
            Self::Help => "Esc Back  Q Quit",
        }
    }
}

enum Action {
    Quit,
    OpenPicker(View),
    Pick(Option<Period>, bool),
    Final,
    Refresh,
    RefreshAll,
    Toggle,
    SignIn,
    Portal,
}

#[derive(Clone)]
struct Choice {
    period: Option<Period>,
    name: String,
    context: String,
}

impl Choice {
    fn id(&self) -> Option<&str> {
        self.period.as_ref().map(|period| period.id.as_str())
    }
}

fn choices(state: &State) -> Vec<Choice> {
    let current = state.gradebook.as_ref();
    let active = current.map(|b| b.period_id.as_str());
    let mut periods: Vec<&Period> = current
        .map(|b| b.periods.iter().collect())
        .unwrap_or_default();
    if let Some(saved) = state.selected() {
        if !periods.iter().any(|period| period.id == saved.id) {
            periods.push(saved);
        }
    }
    let mut choices: Vec<_> = periods
        .into_iter()
        .map(|period| {
            let (name, context) = if period.source == "Portal" {
                portal_mark_label(&clean(&period.name), &clean(&period.context))
            } else {
                (clean(&period.name), clean(&period.context))
            };
            if Some(period.id.as_str()) == active {
                Choice {
                    period: None,
                    name: format!("{name} · Current"),
                    context,
                }
            } else {
                Choice {
                    period: Some(period.clone()),
                    name,
                    context,
                }
            }
        })
        .collect();
    if !choices.iter().any(|choice| choice.period.is_none()) {
        let name = current.map(|b| clean(&b.period)).unwrap_or_default();
        choices.insert(
            0,
            Choice {
                period: None,
                name: if name.is_empty() {
                    "Current".into()
                } else {
                    format!("{name} · Current")
                },
                context: String::new(),
            },
        );
    }
    choices
}

fn joined<const N: usize>(values: [&str; N]) -> String {
    values
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("  ·  ")
}

fn roster(courses: &[Course], span: usize) -> Vec<String> {
    let teacher_width = if span >= 74 { 21 } else { 0 };
    let grade_width = if span >= 38 { 13 } else { 9 };
    let title_width = span
        .saturating_sub(grade_width + teacher_width + if teacher_width > 0 { 4 } else { 2 })
        .max(1);
    courses
        .iter()
        .map(|course| {
            let title = padded(&course.title, title_width);
            let mut score = if span < 38 {
                percent(course.percent)
            } else {
                course_grade(course)
            };
            if score.is_empty() {
                score = course_grade(course);
            }
            let teacher = if teacher_width > 0 {
                format!("  {}", padded(&course.teacher, teacher_width))
            } else {
                String::new()
            };
            format!(
                "{title}{teacher}  {:>grade_width$}",
                clip(&score, grade_width)
            )
        })
        .collect()
}

fn class_distribution(course: &Course, width: usize) -> Vec<String> {
    let Some(groups) = &course.class_distribution else {
        return Vec::new();
    };
    let mut rows = vec!["Class grade distribution".into()];
    if groups.is_empty() {
        rows.extend(wrap(
            "StudentVUE has no class chart for this class and period.",
            width,
        ));
    } else {
        let chart_width = width.saturating_sub(18).min(28);
        let mark_width = groups
            .iter()
            .map(|group| crate::display::width(clean(&group.mark).trim()))
            .max()
            .unwrap_or(4)
            .clamp(4, 6);
        rows.push(format!("{:<mark_width$}  {:>7}", "Mark", "Share"));
        for group in groups {
            let mark = padded(&group.mark, mark_width);
            let length = if group.share > 0. && chart_width > 0 {
                ((group.share * chart_width as f64 / 100.).round() as usize).clamp(1, chart_width)
            } else {
                0
            };
            rows.push(
                format!(
                    "{mark}  {:>7}  {}",
                    percent(Some(group.share)),
                    "█".repeat(length)
                )
                .trim_end()
                .into(),
            );
        }
    }
    rows.push(String::new());
    rows
}

fn category_breakdown(course: &Course, span: usize) -> Vec<String> {
    let mut rows = vec!["Grade breakdown".into()];
    let Some(categories) = &course.categories else {
        rows.extend([
            "Refresh this period to load the category breakdown.".into(),
            String::new(),
        ]);
        return rows;
    };
    if categories.is_empty() {
        rows.extend([
            "StudentVUE has no category breakdown for this course.".into(),
            String::new(),
        ]);
        return rows;
    }
    let weighted = categories.iter().any(|c| c.weight.is_some());
    let wide = span >= 62;
    let name_width = span.saturating_sub(if weighted { 39 } else { 24 });
    if wide {
        let heading = if weighted {
            format!("  {:>13}", "Weight")
        } else {
            String::new()
        };
        rows.push(format!(
            "{:<name_width$}{heading}  {:>8}  {:>12}",
            "Category", "Score", "Points"
        ));
    }
    for category in categories {
        let score = match (category.points, category.possible) {
            (Some(points), Some(total)) if total > 0. => percent(Some(points / total * 100.)),
            _ => "—".into(),
        };
        let total = if category.points.is_some() {
            points_text(category.points, category.possible)
        } else {
            String::new()
        };
        let weight = category
            .weight
            .map(|w| percent(Some(w)))
            .unwrap_or_else(|| "—".into());
        if wide {
            let mut names = wrap(&category.name, name_width).into_iter();
            let title = padded(&names.next().unwrap_or_default(), name_width);
            let weight_column = if weighted {
                let bars = ((category.weight.unwrap_or(0.) * 0.06).round() as usize).min(6);
                format!("  {:<6} {weight:>6}", "█".repeat(bars))
            } else {
                String::new()
            };
            let total = if total.is_empty() { "—" } else { &total };
            rows.push(format!(
                "{title}{weight_column}  {score:>8}  {:>12}",
                clip(total, 12)
            ));
            rows.extend(names);
        } else {
            rows.extend(wrap(&category.name, span));
            let weight = if category.weight.is_some() {
                format!("{weight} weight")
            } else {
                String::new()
            };
            let caption = [weight.as_str(), score.as_str(), total.as_str()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            rows.extend(
                wrap(&caption, span.saturating_sub(2).max(1))
                    .into_iter()
                    .map(|line| format!("  {line}")),
            );
        }
    }
    rows.push(String::new());
    rows
}

fn details(course: &Course, span: usize) -> Vec<String> {
    let mut rows = class_distribution(course, span);
    rows.extend(category_breakdown(course, span));
    if course.assignments.is_empty() {
        rows.push("No assignments reported.".into());
        return rows;
    }
    let wide = span >= 68;
    let name_width = if wide { span - 27 } else { span };
    rows.push(if wide {
        format!(
            "{:<name_width$}  {:>13}  {:>10}",
            "Assignment title", "Score", "Due"
        )
    } else {
        "Assignments".into()
    });
    for entry in &course.assignments {
        let title = if entry.title.trim().is_empty() {
            MISSING_TITLE
        } else {
            &entry.title
        };
        let mut title = wrap(title, name_width).into_iter();
        if wide {
            let first = padded(&title.next().unwrap_or_default(), name_width);
            rows.push(format!(
                "{first}  {:>13}  {:>10}",
                clip(&entry.score, 13),
                clip(&entry.date, 10)
            ));
            rows.extend(title);
        } else {
            rows.extend(title);
            let details = joined([&clean(&entry.score), &clean(&entry.date)]);
            if !details.is_empty() {
                rows.push(format!("  {details}"));
            }
        }
    }
    rows
}

fn compare(left: &[Course], right: &[Course], span: usize) -> Vec<String> {
    let mut indices: HashMap<_, VecDeque<usize>> = HashMap::new();
    for (index, course) in right.iter().enumerate() {
        indices
            .entry(course_key(course))
            .or_default()
            .push_back(index);
    }
    let mut used = vec![false; right.len()];
    let mut rows = Vec::new();
    let mut add = |title: &str, before: &str, after: &str| {
        let marks = format!("{before:>11}  →  {after:>11}");
        if span >= 58 {
            rows.push(format!("{} {marks}", padded(title, span - 29)));
        } else {
            rows.push(title.into());
            rows.push(format!("  {marks}"));
        }
    };
    for course in left {
        let partner = indices
            .get_mut(&course_key(course))
            .and_then(VecDeque::pop_front);
        let translated = partner.map(|index| {
            used[index] = true;
            course_grade(&right[index])
        });
        add(
            &course.title,
            &course_grade(course),
            translated.as_deref().unwrap_or("—"),
        );
    }
    for (index, course) in right.iter().enumerate() {
        if !used[index] {
            add(&course.title, "—", &course_grade(course));
        }
    }
    rows
}

struct Terminal {
    out: Stdout,
}

impl Terminal {
    fn open() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let mut screen = Self { out: io::stdout() };
        crossterm::execute!(screen.out, EnterAlternateScreen, Hide)?;
        Ok(screen)
    }

    fn line(
        &mut self,
        x: usize,
        y: usize,
        line: &str,
        span: usize,
        style: Style,
    ) -> io::Result<()> {
        let text = clip(line, span);
        crossterm::queue!(
            self.out,
            MoveTo(x as u16, y as u16),
            SetAttribute(Attribute::Reset)
        )?;
        match style {
            Style::Accent => {
                crossterm::queue!(
                    self.out,
                    SetAttribute(Attribute::Bold),
                    SetForegroundColor(Color::DarkCyan)
                )?;
            }
            Style::Dim => {
                crossterm::queue!(self.out, SetAttribute(Attribute::Dim))?;
            }
            Style::Selected => {
                crossterm::queue!(self.out, SetAttribute(Attribute::Reverse))?;
            }
            Style::Plain => {}
        }
        crossterm::queue!(self.out, Print(text), SetAttribute(Attribute::Reset))?;
        Ok(())
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = crossterm::execute!(self.out, Show, LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}

#[derive(Clone, Copy)]
enum Style {
    Plain,
    Accent,
    Dim,
    Selected,
}

struct Screen<'a> {
    state: &'a State,
    book: &'a Gradebook,
    date: Option<crate::model::Timestamp>,
    comparison: Option<&'a Period>,
    picks: Vec<Choice>,
    status: &'a str,
    automatic: &'static str,
    mode: View,
    course_index: usize,
    period_index: usize,
    offset: usize,
    start: usize,
}

struct Layout {
    title: String,
    note: String,
    rows: Vec<String>,
    selected: Option<usize>,
}

impl Screen<'_> {
    fn layout(&self, span: usize) -> Layout {
        let signed = self.state.signed_in();
        let label = if self.book.period.is_empty() {
            if signed {
                "Current grades".into()
            } else {
                "Connect StudentVUE".into()
            }
        } else {
            clean(&self.book.period)
        };
        let mut view = Layout {
            title: "Gradebar".into(),
            note: joined([&label, &updated(self.date)]),
            rows: Vec::new(),
            selected: None,
        };
        let course = self.book.courses.get(self.course_index);
        match (self.mode, course) {
            (View::Periods | View::ComparePeriods, _) => {
                view.title = if self.mode == View::Periods {
                    "Grading periods".into()
                } else {
                    format!("Compare {label} with…")
                };
                view.note.clear();
                for choice in &self.picks {
                    let saved = choice
                        .id()
                        .is_some_and(|id| self.state.period_books.contains_key(id));
                    let context = if choice.context == choice.name {
                        ""
                    } else {
                        &choice.context
                    };
                    view.rows.push(joined([
                        &choice.name,
                        context,
                        if saved { "Saved" } else { "" },
                    ]));
                }
                if self.picks.is_empty() {
                    view.rows
                        .push("StudentVUE has no other grading periods to compare.".into());
                } else {
                    view.selected = Some(self.period_index);
                    if self.picks.len() == 1 && self.mode == View::Periods {
                        view.rows
                            .push("StudentVUE lists only the current period.".into());
                    }
                }
            }
            (View::Detail, Some(course)) => {
                view.title = clean(&course.title);
                view.note = joined([&course_grade(course), &clean(&course.teacher), &label]);
                view.rows = details(course, span);
            }
            (View::History, Some(course)) => {
                view.title = format!("{} · History", clean(&course.title));
                let points = self
                    .state
                    .history_for(self.book, course)
                    .unwrap_or_default();
                let history_row = |point: &GradePoint| {
                    format!(
                        "{}  {}",
                        point.date.format("%b %d %Y, %H:%M"),
                        grade(&point.letter, point.percent)
                    )
                };
                view.rows = points.iter().rev().map(history_row).collect();
                if view.rows.is_empty() {
                    view.rows.push(
                        self.date
                            .map(|date| history_row(&GradePoint::new(course, date)))
                            .unwrap_or_else(|| {
                                "Refresh this period to start recording grade changes.".into()
                            }),
                    );
                }
            }
            (View::Compare, _) => {
                let other = self
                    .state
                    .snapshot(self.comparison.map(|p| p.id.as_str()))
                    .map(|(book, _)| book);
                let other_label = other
                    .map(|book| clean(&book.period))
                    .filter(|label| !label.is_empty())
                    .unwrap_or_else(|| "Current".into());
                view.title = "Compare periods".into();
                view.note = format!("{label}  →  {other_label}");
                view.rows = compare(
                    &self.book.courses,
                    other.map(|b| b.courses.as_slice()).unwrap_or_default(),
                    span,
                );
                if view.rows.is_empty() {
                    view.rows.push("No grades to compare.".into());
                }
            }
            (View::Help, _) => {
                view.title = "Gradebar shortcuts".into();
                view.note.clear();
                view.rows = [
                    "↑ ↓    Select a course or scroll",
                    "Enter  Open assignments",
                    "T      Choose grading period",
                    "C      Compare with another period",
                    "H      Grade-change history",
                    "F      Weighted-final calculator",
                    "R      Refresh this period",
                    "U      Refresh all periods",
                    &format!("A      Automatic refresh is {}", self.automatic),
                    "S      Sign in",
                    "P      District portal",
                    "Q      Quit",
                ]
                .into_iter()
                .map(str::to_owned)
                .collect();
            }
            (_, None) => {
                view.rows.push(
                    if signed {
                        "No courses in this grading period."
                    } else {
                        "Press S to sign in."
                    }
                    .into(),
                );
            }
            _ => {
                view.rows = roster(&self.book.courses, span);
                view.selected = Some(self.course_index);
            }
        }
        view
    }

    fn draw(&mut self, terminal: &mut Terminal) -> Result<(usize, usize)> {
        let (width_u16, height_u16) = terminal::size()?;
        let (columns, height) = (usize::from(width_u16), usize::from(height_u16));
        let span = columns.saturating_sub(2).clamp(1, 108);
        let margin = columns.saturating_sub(span) / 2;
        let view = self.layout(span);
        let mut footers = vec![self.mode.help().to_owned()];
        if self.mode == View::Courses {
            const EXPANDED: &str = "↑↓ Select  Enter Open  T Periods  C Compare  H History  F Final  R Refresh  Q Quit";
            if span >= width(EXPANDED) {
                footers[0] = EXPANDED.into();
                footers.push(format!(
                    "A Auto {}  U Refresh all  S Sign in  P Portal  ? Help",
                    self.automatic
                ));
            } else {
                footers.push(format!(
                    "A Auto {}  U Refresh all  R Refresh",
                    self.automatic
                ));
            }
        }
        if height < 9 {
            footers.truncate(1);
        }
        let body_top = if height < 9 { 2 } else { 3 };
        let notices = if !self.status.is_empty() && height >= 8 {
            wrap(self.status, span)
                .into_iter()
                .take(2)
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let notice_top = height.saturating_sub(footers.len() + notices.len());
        let capacity = notice_top.saturating_sub(body_top + usize::from(height >= 10));
        if let Some(cursor) = view.selected {
            self.start = self
                .start
                .min(cursor)
                .max((cursor + 1).saturating_sub(capacity));
        } else {
            self.start = self.offset;
        }
        self.start = self.start.min(view.rows.len().saturating_sub(capacity));
        terminal.out.queue(Clear(ClearType::All))?;
        terminal.line(margin, 0, &view.title, span, Style::Accent)?;
        if height >= 4 {
            terminal.line(margin, 1, &view.note, span, Style::Dim)?;
        }
        for (index, row) in view.rows.iter().enumerate().skip(self.start).take(capacity) {
            let y = body_top + index - self.start;
            if view.selected == Some(index) {
                terminal.line(margin, y, &padded(row, span), span, Style::Selected)?;
            } else {
                terminal.line(margin, y, row, span, Style::Plain)?;
            }
        }
        if view.rows.len() > capacity && height >= 10 {
            let range = format!(
                "{}–{} of {}",
                (self.start + 1).min(view.rows.len()),
                (self.start + capacity).min(view.rows.len()),
                view.rows.len()
            );
            terminal.line(
                margin,
                notice_top.saturating_sub(1),
                &range,
                span,
                Style::Dim,
            )?;
        }
        for (index, line) in notices.iter().enumerate() {
            terminal.line(margin, notice_top + index, line, span, Style::Accent)?;
        }
        for (index, line) in footers.iter().enumerate() {
            terminal.line(
                margin,
                height.saturating_sub(footers.len()) + index,
                line,
                span,
                Style::Dim,
            )?;
        }
        terminal.out.flush()?;
        Ok((capacity, view.rows.len()))
    }

    fn navigate(&mut self, direction: isize, capacity: usize, rows: usize) {
        match self.mode {
            View::Periods | View::ComparePeriods => {
                self.period_index = self
                    .period_index
                    .saturating_add_signed(direction)
                    .min(self.picks.len().saturating_sub(1));
            }
            View::Courses => {
                self.course_index = self
                    .course_index
                    .saturating_add_signed(direction)
                    .min(self.book.courses.len().saturating_sub(1));
            }
            _ => {
                self.offset = self
                    .start
                    .saturating_add_signed(direction)
                    .min(rows.saturating_sub(capacity));
            }
        }
    }

    fn set_mode(&mut self, mode: View) {
        self.mode = mode;
        self.start = 0;
        self.offset = 0;
    }
}

fn screen(
    state: &State,
    automatic: bool,
    initial: View,
    message: &str,
    selected: &mut usize,
    comparison: Option<&Period>,
) -> Result<Action> {
    let empty = Gradebook::default();
    let (book, date) = state.selected_snapshot().unwrap_or((&empty, None));
    let selected_id = state.selected().map(|p| p.id.as_str());
    let mut picks = choices(state);
    if initial == View::ComparePeriods {
        picks.retain(|choice| choice.id() != selected_id);
    }
    let period_index = if initial == View::Periods {
        picks
            .iter()
            .position(|p| p.id() == selected_id)
            .unwrap_or(0)
    } else {
        0
    };
    let mut screen = Screen {
        state,
        book,
        date,
        comparison,
        picks,
        status: if message.is_empty() {
            &state.problem
        } else {
            message
        },
        automatic: if automatic { "on" } else { "off" },
        mode: initial,
        course_index: (*selected).min(book.courses.len().saturating_sub(1)),
        period_index,
        offset: 0,
        start: 0,
    };
    let mut terminal = Terminal::open()?;
    let action = loop {
        let (capacity, rows) = screen.draw(&mut terminal)?;
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        let page = capacity.max(1) as isize;
        match key.code {
            KeyCode::Char('q' | 'Q') => break Action::Quit,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                break Action::Quit;
            }
            KeyCode::Esc => screen.set_mode(View::Courses),
            KeyCode::Up | KeyCode::Char('k') => screen.navigate(-1, capacity, rows),
            KeyCode::Down | KeyCode::Char('j') => screen.navigate(1, capacity, rows),
            KeyCode::PageUp => screen.navigate(-page, capacity, rows),
            KeyCode::PageDown => screen.navigate(page, capacity, rows),
            KeyCode::Enter => match screen.mode {
                View::Periods | View::ComparePeriods => {
                    if let Some(choice) = screen.picks.get(screen.period_index) {
                        break Action::Pick(
                            choice.period.clone(),
                            screen.mode == View::ComparePeriods,
                        );
                    }
                }
                View::Courses if !book.courses.is_empty() => screen.set_mode(View::Detail),
                _ => {}
            },
            KeyCode::Char('h' | 'H')
                if !book.courses.is_empty()
                    && matches!(screen.mode, View::Courses | View::Detail) =>
            {
                screen.set_mode(View::History)
            }
            KeyCode::Char('f' | 'F')
                if !book.courses.is_empty()
                    && matches!(screen.mode, View::Courses | View::Detail) =>
            {
                break Action::Final;
            }
            KeyCode::Char('?') => screen.set_mode(View::Help),
            KeyCode::Char('t' | 'T') => break Action::OpenPicker(View::Periods),
            KeyCode::Char('c' | 'C') => break Action::OpenPicker(View::ComparePeriods),
            KeyCode::Char('r' | 'R') => break Action::Refresh,
            KeyCode::Char('u' | 'U') => break Action::RefreshAll,
            KeyCode::Char('a' | 'A') => break Action::Toggle,
            KeyCode::Char('s' | 'S') => break Action::SignIn,
            KeyCode::Char('p' | 'P') => break Action::Portal,
            _ => {}
        }
    };
    *selected = screen.course_index;
    Ok(action)
}

pub fn run(app: &App) -> Result<()> {
    let mut message_text = String::new();
    let mut view = View::Courses;
    let mut comparison = None;
    let mut selected = 0;
    loop {
        let state = app.store.read()?;
        let action = screen(
            &state,
            app.store.automatic()?,
            view,
            &message_text,
            &mut selected,
            comparison.as_ref(),
        )?;
        if matches!(action, Action::Quit) {
            return Ok(());
        }
        view = View::Courses;
        let result = (|| match action {
            Action::Quit => unreachable!("quit handled before running the action"),
            Action::Final => {
                let course = state
                    .selected_snapshot()
                    .and_then(|(book, _)| book.courses.get(selected))
                    .ok_or_else(|| message("Select a course first."))?;
                final_calculator(course)
            }
            Action::OpenPicker(mode) => {
                if !state.signed_in() {
                    return Err(message("Press S to sign in first."));
                }
                view = mode;
                if state
                    .gradebook
                    .as_ref()
                    .is_none_or(|book| book.period_id.is_empty() && book.periods.is_empty())
                {
                    println!("Loading grading periods…");
                    app.sync(None)?;
                }
                Ok(String::new())
            }
            Action::Pick(period, compare) => {
                if let Some(period) = &period {
                    if state.snapshot(Some(&period.id)).is_none() {
                        println!("Loading {}…", clean(&period.name));
                        app.sync(Some(period))?;
                    }
                }
                if compare {
                    comparison = period;
                    view = View::Compare;
                } else {
                    app.remember_period(period.as_ref())?;
                    selected = 0;
                }
                Ok(String::new())
            }
            Action::Refresh => {
                println!("Refreshing StudentVUE…");
                app.sync(state.selected())
            }
            Action::RefreshAll => {
                println!("Refreshing all grading periods…");
                Ok(app.sync_all(false, true)?.unwrap_or_default())
            }
            Action::Toggle => app.toggle_auto_refresh(),
            Action::SignIn => {
                let notice = app.sign_in()?;
                selected = 0;
                Ok(notice)
            }
            Action::Portal => app.open_portal(),
        })();
        message_text = result.unwrap_or_else(|error| {
            let text = error.to_string();
            if text.is_empty() {
                "Cancelled.".into()
            } else {
                text
            }
        });
    }
}
