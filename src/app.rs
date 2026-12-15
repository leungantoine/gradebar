use std::{
    io::{self, IsTerminal, Write},
    process::{Command, Stdio},
    time::Duration,
};

use uuid::Uuid;
use wait_timeout::ChildExt;

use crate::{
    display::{clean, course_grade, updated},
    error::{Error, Result, message},
    model::{Course, Gradebook, Period, State, Timestamp, now},
    store::Store,
    studentvue::{Client, LOGIN_PAGE, district_origin, parse_number},
};

pub struct App {
    pub store: Store,
}

impl App {
    pub fn new() -> Result<Self> {
        Ok(Self {
            store: Store::user()?,
        })
    }

    pub fn show(&self) -> Result<()> {
        let state = self.store.read()?;
        let (book, date) = state
            .selected_snapshot()
            .ok_or_else(|| message("Run gradebar login to connect your district."))?;
        println!(
            "{}",
            if book.period.is_empty() {
                "Current grades".into()
            } else {
                clean(&book.period)
            }
        );
        for course in &book.courses {
            println!("{:>11}  {}", course_grade(course), clean(&course.title));
        }
        println!("{}", updated(date));
        if !state.problem.is_empty() {
            println!("{}", clean(&state.problem));
        }
        Ok(())
    }

    pub fn sign_in(&self) -> Result<String> {
        if !io::stdin().is_terminal() {
            return Err(message("Run gradebar login in an interactive terminal."));
        }
        let prior = self.store.read()?;
        let origin = district_origin(&prompt("District StudentVUE URL", &prior.origin)?)?;
        let previous_user = if origin == prior.origin {
            &prior.username
        } else {
            ""
        };
        let username = prompt("Student username", previous_user)?;
        if username.is_empty() || username.contains(':') || username.chars().any(char::is_control) {
            return Err(message("Enter a valid StudentVUE username."));
        }
        let password = rpassword::prompt_password("StudentVUE password ")?;
        if password.is_empty() {
            return Err(message("Enter your StudentVUE password."));
        }
        let method = {
            let _lock = self.store.lock("lock", false)?;
            let old = self.store.read()?;
            let same_account = origin == old.origin && username == old.username;
            let preferred = if same_account {
                old.method.as_str()
            } else {
                ""
            };
            let (book, session) = Client::new(&origin)?
                .open(&username, &password, preferred, None)
                .map_err(|error| match error {
                    Error::Browser(details) => message(format!("{details} {origin}{LOGIN_PAGE}")),
                    error => error,
                })?;
            let method = session.method();
            let profile = Uuid::new_v4().simple().to_string();
            keyring("store", &profile, Some(&password))?;
            let previous_profile = old.profile.clone();
            let mut state = if same_account { old } else { State::default() };
            state.origin = origin;
            state.username = username;
            state.profile = profile;
            state.method = method.into();
            state.record_book(book, None, now());
            if let Err(error) = self.store.save(&state) {
                let _ = keyring("clear", &state.profile, None);
                return Err(error);
            }
            if !previous_profile.is_empty() && keyring("clear", &previous_profile, None).is_err() {
                return Err(message(
                    "Signed in with the new credentials. The previous keyring entry could not be cleared.",
                ));
            }
            method
        };
        self.queue_auto_refresh();
        Ok(format!("Signed in through {method}."))
    }

    pub fn remember_period(&self, period: Option<&Period>) -> Result<()> {
        let _lock = self.store.lock("lock", false)?;
        let mut state = self.store.read()?;
        if !state.signed_in() {
            return Err(message("Press S to sign in first."));
        }
        let next = period.cloned().or_else(|| {
            let book = state.gradebook.as_ref()?;
            book.periods
                .iter()
                .find(|period| period.id == book.period_id)
                .cloned()
        });
        if next
            .as_ref()
            .is_some_and(|p| state.snapshot(Some(&p.id)).is_none())
        {
            return Err(message(
                "Gradebar could not save the selection. Open that grading period again.",
            ));
        }
        state.selected_period = next;
        self.store.save(&state)
    }

    pub fn sync(&self, period: Option<&Period>) -> Result<String> {
        let _lock = self.store.lock("lock", false)?;
        let mut state = self.store.read()?;
        ensure_account(&state)?;
        let opened = (|| {
            let password = password(&state.profile)?;
            Client::new(&state.origin)?.open(&state.username, &password, &state.method, period)
        })();
        let (book, session) = match opened {
            Ok(value) => value,
            Err(error) => {
                if !matches!(error, Error::PeriodUnavailable)
                    && (period.is_none() || matches!(error, Error::Rejected))
                {
                    save_problem(&self.store, &mut state, &error)?;
                }
                return Err(error);
            }
        };
        let label = if book.period.is_empty() {
            "grades".into()
        } else {
            book.period.clone()
        };
        self.save_refresh(&mut state, book, session.method(), period)?;
        Ok(format!("Updated {label}."))
    }

    fn save_refresh(
        &self,
        state: &mut State,
        book: Gradebook,
        method: &str,
        period: Option<&Period>,
    ) -> Result<()> {
        if period.is_none() {
            state.method = method.into();
        }
        state.record_book(book, period, now());
        self.store.save(state)
    }

    fn save_bulk_period(
        &self,
        profile: &str,
        book: Gradebook,
        method: &str,
        period: Option<&Period>,
        started: Timestamp,
    ) -> Result<bool> {
        let _lock = self.store.lock("lock", true)?;
        let mut state = self.store.read()?;
        if state.profile != profile || state.status == "rejected" {
            return Ok(false);
        }
        let previous = state
            .snapshot(period.map(|p| p.id.as_str()))
            .and_then(|(_, date)| date);
        if previous.is_none_or(|date| date <= started) {
            self.save_refresh(&mut state, book, method, period)?;
        }
        Ok(true)
    }

    pub fn sync_all(&self, automatic: bool, progress: bool) -> Result<Option<String>> {
        let result = self.bulk_refresh(automatic, progress);
        if automatic && matches!(result, Err(Error::Busy)) {
            Ok(None)
        } else {
            result
        }
    }

    fn bulk_refresh(&self, automatic: bool, progress: bool) -> Result<Option<String>> {
        if automatic && !self.store.automatic()? {
            return Ok(None);
        }
        let _lock = self.store.lock("refresh-all.lock", false)?;
        let state = self.store.read()?;
        if automatic && (!state.signed_in() || state.status == "rejected") {
            return Ok(None);
        }
        ensure_account(&state)?;
        let mut refreshed = 0;
        let mut skipped = 0;
        let result = (|| {
            let password = password(&state.profile)?;
            let started = now();
            let (book, mut session) = Client::new(&state.origin)?.open(
                &state.username,
                &password,
                &state.method,
                None,
            )?;
            let periods = book.periods.clone();
            let current = book.period_id.clone();
            if !self.save_bulk_period(&state.profile, book, session.method(), None, started)? {
                return Ok(());
            }
            refreshed += 1;
            for period in periods.iter().filter(|p| p.id != current) {
                if automatic && !self.store.automatic()? {
                    break;
                }
                let latest = self.store.read()?;
                if latest.profile != state.profile || latest.status == "rejected" {
                    break;
                }
                if progress {
                    println!("Refreshing {}…", clean(&period.name));
                }
                let started = now();
                match session.read(Some(period)) {
                    Ok(book) => {
                        if !self.save_bulk_period(
                            &state.profile,
                            book,
                            session.method(),
                            Some(period),
                            started,
                        )? {
                            break;
                        }
                        refreshed += 1;
                    }
                    Err(Error::PeriodUnavailable) => skipped += 1,
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            let _lock = self.store.lock("lock", true)?;
            let mut latest = self.store.read()?;
            if latest.profile == state.profile
                && (matches!(error, Error::Rejected) || refreshed == 0)
            {
                save_problem(&self.store, &mut latest, &error)?;
            }
            return if refreshed == 0 {
                Err(error)
            } else {
                Err(message(format!(
                    "Updated {refreshed} periods before the refresh stopped. {error}"
                )))
            };
        }
        if refreshed == 0 {
            return Ok(None);
        }
        let plural = if refreshed == 1 { "period" } else { "periods" };
        let mut result = format!("Updated {refreshed} grading {plural}.");
        if skipped > 0 {
            result.push_str(&format!(" {skipped} unavailable."));
        }
        Ok(Some(result))
    }

    pub fn toggle_auto_refresh(&self) -> Result<String> {
        if self.store.toggle_automatic()? {
            self.queue_auto_refresh();
            Ok("Automatic refresh is on.".into())
        } else {
            Ok("Automatic refresh is off.".into())
        }
    }

    fn queue_auto_refresh(&self) {
        if self.store.automatic().unwrap_or(false) {
            let _ = child_output(
                Command::new("systemctl").args([
                    "--user",
                    "start",
                    "--no-block",
                    "gradebar-refresh.service",
                ]),
                None,
                Duration::from_secs(3),
            );
        }
    }

    pub fn open_portal(&self) -> Result<String> {
        let mut origin = self.store.read()?.origin;
        if origin.is_empty() {
            origin = district_origin(&prompt("District StudentVUE URL", "")?)?;
        }
        let url = format!("{origin}{LOGIN_PAGE}");
        let status = Command::new("xdg-open").arg(&url).status();
        if status.is_ok_and(|s| s.success()) {
            Ok("Opened the district portal.".into())
        } else {
            Err(message(format!("Open {url} in your browser.")))
        }
    }

    pub fn logout(&self) -> Result<String> {
        let _lock = self.store.lock("lock", false)?;
        let state = self.store.read()?;
        if state.signed_in() {
            keyring("clear", &state.profile, None)?;
        }
        self.store.forget()?;
        Ok("Signed out and cleared the local grades.".into())
    }
}

fn ensure_account(state: &State) -> Result<()> {
    if !state.signed_in() {
        Err(message("Run gradebar login to connect your district."))
    } else if state.status == "rejected" {
        Err(if state.problem.is_empty() {
            Error::Rejected
        } else {
            message(state.problem.clone())
        })
    } else {
        Ok(())
    }
}

fn save_problem(store: &Store, state: &mut State, error: &Error) -> Result<()> {
    state.status = if matches!(error, Error::Rejected) {
        "rejected"
    } else {
        "stale"
    }
    .into();
    state.problem = error.to_string();
    store.save(state)
}

fn child_output(
    command: &mut Command,
    input: Option<&str>,
    timeout: Duration,
) -> io::Result<std::process::Output> {
    let stdin = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let mut child = command
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(input) = input {
        let write = child
            .stdin
            .take()
            .expect("piped stdin")
            .write_all(input.as_bytes());
        if let Err(error) = write {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
    }
    if child.wait_timeout(timeout)?.is_none() {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::new(io::ErrorKind::TimedOut, "command timed out"));
    }
    child.wait_with_output()
}

fn keyring(action: &str, profile: &str, input: Option<&str>) -> Result<String> {
    let mut command = Command::new("secret-tool");
    command.arg(action);
    if action == "store" {
        command.arg("--label=Gradebar StudentVUE password");
    }
    let output = child_output(
        command.args(["application", "gradebar", "profile", profile]),
        input,
        Duration::from_secs(30),
    )
    .map_err(|_| message("The desktop keyring is unavailable. Unlock it and try again."))?;
    if !output.status.success() {
        return Err(message(
            "Could not access the Gradebar password in the desktop keyring. Unlock it and try again.",
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text.strip_suffix('\n').unwrap_or(&text).into())
}

fn password(profile: &str) -> Result<String> {
    let password = keyring("lookup", profile, None)?;
    if password.is_empty() {
        Err(message("The Gradebar password is missing. Sign in again."))
    } else {
        Ok(password)
    }
}

fn prompt(label: &str, default: &str) -> Result<String> {
    if default.is_empty() {
        print!("{label} ");
    } else {
        print!("{label} [{default}] ");
    }
    io::stdout().flush()?;
    let mut answer = String::new();
    if io::stdin().read_line(&mut answer)? == 0 {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
    }
    let value = answer.trim();
    Ok(if value.is_empty() { default } else { value }.into())
}

pub fn final_calculator(course: &Course) -> Result<String> {
    println!("\nWeighted final for {}", clean(&course.title));
    let default = course.percent.map(|p| format!("{p}%")).unwrap_or_default();
    let input = prompt("Grade before the final", &default)?;
    let current = parse_number(&input);
    let weight = parse_number(&prompt("Final weight as a percentage", "")?);
    let (Some(current), Some(weight)) = (current, weight) else {
        return Err(message(
            "Enter a current grade and a final weight above 0% and at most 100%.",
        ));
    };
    if current < 0. || weight <= 0. || weight > 100. {
        return Err(message(
            "Enter a current grade and a final weight above 0% and at most 100%.",
        ));
    }
    let goal = parse_number(&prompt("Target course grade (Enter to skip)", "")?);
    let exam = parse_number(&prompt("Practice final score (Enter to skip)", "")?);
    let baseline = current * (100. - weight) / 100.;
    let mut results = Vec::new();
    if let Some(goal) = goal {
        let needed = ((goal - baseline) * 100. / weight).max(0.);
        results.push(format!(
            "Need {needed:.2}% on the final for a {goal}% course grade."
        ));
    }
    if let Some(exam) = exam {
        let projected = baseline + exam * weight / 100.;
        results.push(format!(
            "A {exam}% final gives a {projected:.2}% course grade."
        ));
    }
    Ok(if results.is_empty() {
        "No target or practice score entered.".into()
    } else {
        results.join(" ")
    })
}
