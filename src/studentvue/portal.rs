use std::{collections::HashMap, sync::OnceLock};

use regex_lite::Regex;
use scraper::{Html, Selector};
use serde_json::{Value, json};
use url::{Url, form_urlencoded};

use super::normalize::{assignment_title, course_item_titles, date, portal_categories};
use super::{
    Client, GRADE_PAGE, LOGIN_PAGE, credential_error, fields, first_text, list, numeric, text,
};
use crate::{
    display::points_text,
    error::{Error, Result, message},
    model::{Assignment, Course, Gradebook, MISSING_TITLE, Period, Share, portal_mark_label},
};

type Charts = HashMap<(String, String), Vec<Share>>;

#[derive(Debug, Clone)]
struct Choice {
    period: Period,
    school_id: Value,
    org_year: Value,
    group: String,
    mark: String,
    default_group: bool,
    semester: bool,
}

pub(super) struct Portal {
    student: String,
    choices: Vec<Choice>,
    default: usize,
    current_mark: String,
    charts: Option<Charts>,
    assignment_titles: HashMap<(String, String, String), HashMap<String, String>>,
}

impl Portal {
    pub(super) fn login(client: &Client, username: &str, password: &str) -> Result<Self> {
        let page = client.request(LOGIN_PAGE, None, &[])?;
        let browser = || Error::Browser("Finish your district's sign-in in the browser.".into());
        if page.redirect() {
            return Err(browser());
        }
        page.check(false)?;
        let (action, fields) = login_form(&page.text(), username, password)
            .ok_or_else(|| Error::Browser("The district portal needs a browser sign-in.".into()))?;
        let destination = portal_path(&client.origin, LOGIN_PAGE, &action).ok_or_else(browser)?;
        let body = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields)
            .finish();
        let referer = format!("{}{LOGIN_PAGE}", client.origin);
        let reply = client.request(
            &destination,
            Some(body),
            &[
                ("Content-Type", "application/x-www-form-urlencoded"),
                ("Origin", &client.origin),
                ("Referer", &referer),
            ],
        )?;
        if reply.status == 200 {
            return if credential_error("", &reply.text()) {
                Err(Error::Rejected)
            } else {
                Err(Error::Browser("Sign-in needs attention in the district portal. Verify your password and complete any prompts there.".into()))
            };
        }
        if !reply.redirect() {
            reply.check(true)?;
        }
        let landing =
            portal_path(&client.origin, &destination, &reply.location).ok_or_else(browser)?;
        if landing.to_ascii_lowercase().contains("login") {
            return Err(Error::Browser(
                "Verify your sign-in in the district portal before retrying.".into(),
            ));
        }
        let page = client.request(GRADE_PAGE, None, &[])?;
        let html = page.text();
        if page.redirect() || html.to_ascii_lowercase().contains("acknowledgements.aspx") {
            return Err(Error::Browser(
                "Open the district portal and complete any required prompts, then refresh.".into(),
            ));
        }
        page.check(false)?;
        Self::from_grade_page(&html)
    }

    fn from_grade_page(html: &str) -> Result<Self> {
        let focus = script_object(html, "PXP.GBFocusData");
        let current = fields(&script_object(html, "PXP.GBCurrentFocus")["FocusArgs"]);
        let student = text(&current["studentgu"]);
        let current_group = first_text(&[&current["gradeperiodgu"], &current["gradingperiodgu"]]);
        let current_mark = text(&current["markperiodgu"]);
        let choices = portal_periods(&focus);
        if student.is_empty() || choices.is_empty() {
            return Err(message(
                "Signed in, but the district portal returned an unreadable gradebook.",
            ));
        }
        let default = choices
            .iter()
            .position(|c| c.group == current_group && c.mark == current_mark)
            .unwrap_or_else(|| {
                let has_active = choices.iter().any(|c| c.default_group);
                choices
                    .iter()
                    .position(|c| (!has_active || c.default_group) && c.semester)
                    .or_else(|| choices.iter().position(|c| c.default_group))
                    .unwrap_or(0)
            });
        Ok(Self {
            student,
            choices,
            default,
            current_mark,
            charts: published_class_charts(html),
            assignment_titles: HashMap::new(),
        })
    }

    pub(super) fn read(
        &mut self,
        client: &Client,
        requested: Option<&Period>,
    ) -> Result<Gradebook> {
        let choice = match requested {
            Some(period) => self
                .choices
                .iter()
                .find(|c| c.period.id == period.id)
                .ok_or(Error::PeriodUnavailable)?,
            None => &self.choices[self.default],
        };
        let queries = PortalQueries::new(client, &self.student);
        let data = queries.service(
            "GradebookFocusClassInfo",
            json!({
                "schoolID": choice.school_id, "markPeriodGU": choice.mark, "AGU": "0",
                "gradingPeriodGU": choice.group, "orgYearGU": choice.org_year,
            }),
        )?;
        let entries = data["Data"]["Classes"].as_array().ok_or_else(|| {
            message("Signed in, but the district portal did not return a class list.")
        })?;
        let mut courses = Vec::new();
        for item in entries
            .iter()
            .filter(|item| !text(&item["ClassDetailControl"]).is_empty())
        {
            let response = queries.service(
                "LoadControl",
                json!({
                    "control": item["ClassDetailControl"],
                    "parameters": {
                        "schoolID":choice.school_id,"markPeriodGU":choice.mark,"AGU":"0",
                        "OrgYearGU":choice.org_year,"gradePeriodGU":choice.group,
                        "classID":item["ID"],"studentGU":self.student,"subjectID":-1,"teacherID":-1,
                        "assignmentID":-1,"standardIdentifier":null,"viewName":null,
                    },
                }),
            )?;
            let key = text(&response["FOCUS_KEY"]).trim().to_owned();
            if key.is_empty() {
                continue;
            }
            let content =
                queries.transfer(&key, "genericdata.classdata", "GetClassData", json!({}))?;
            let grades = list(&content["classGrades"]).next().unwrap_or(&Value::Null);
            let visible: Vec<_> = list(&content["assignments"])
                .filter(|a| !a["hideInPortal"].as_bool().unwrap_or(false))
                .collect();
            // Overlapping grading periods can list the same assignment for the same class.
            // Use titles from this sign-in while fetching scores for every period.
            let class_id = text(&item["ID"]);
            let mut local_titles = HashMap::new();
            let titles = if class_id.is_empty() {
                &mut local_titles
            } else {
                self.assignment_titles
                    .entry((text(&choice.school_id), text(&choice.org_year), class_id))
                    .or_default()
            };
            if visible.iter().any(|assignment| {
                let id = text(&assignment["gradeBookId"]);
                !id.is_empty()
                    && !titles.contains_key(&id)
                    && assignment_title(assignment).is_empty()
            }) && let Ok(items) = queries.transfer(
                &key,
                "pxp.course.content.items",
                "LoadWithOptions",
                json!({
                    "loadOptions":{"sort":[{"selector":"due_date","desc":false}],
                        "filter":[],"group":[{"Selector":"Week","desc":false}],
                        "requireTotalCount":true,"userData":{}},
                    "clientState":{},
                }),
            ) {
                titles.extend(course_item_titles(&items));
            }
            let assignments = visible
                .into_iter()
                .map(|value| {
                    let id = text(&value["gradeBookId"]);
                    let mut title = assignment_title(value);
                    if title.is_empty() {
                        title = titles
                            .get(&id)
                            .cloned()
                            .unwrap_or_else(|| MISSING_TITLE.into());
                    }
                    Assignment {
                        id,
                        title,
                        score: points_text(numeric(&value["score"]), numeric(&value["maxValue"])),
                        date: date(&value["dueDate"]),
                    }
                })
                .collect();
            let class_distribution = self.charts.as_ref().map(|charts| {
                let id = chart_id(&text(&item["ID"]));
                let mark = chart_id(&choice.mark);
                charts
                    .get(&(id.clone(), mark.clone()))
                    .or_else(|| {
                        if requested.is_none() || mark == chart_id(&self.current_mark) {
                            charts.get(&(id, String::new()))
                        } else {
                            None
                        }
                    })
                    .cloned()
                    .unwrap_or_default()
            });
            let title = text(&item["Name"]);
            courses.push(Course {
                title: if title.is_empty() {
                    "Course".into()
                } else {
                    title
                },
                teacher: text(&item["TeacherName"]),
                letter: first_text(&[&grades["manualMark"], &grades["calculatedMark"]]),
                percent: if numeric(&grades["maxValue"]) == Some(100.) {
                    numeric(&grades["totalWeightedPercentage"])
                } else {
                    None
                },
                assignments,
                categories: Some(portal_categories(&content)),
                class_distribution,
            });
        }
        Ok(Gradebook {
            period: choice.period.name.clone(),
            period_id: choice.period.id.clone(),
            periods: self.choices.iter().map(|c| c.period.clone()).collect(),
            courses,
        })
    }
}

struct PortalQueries<'a> {
    client: &'a Client,
    referer: String,
}

impl<'a> PortalQueries<'a> {
    fn new(client: &'a Client, student: &str) -> Self {
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair("studentGU", student)
            .finish();
        Self {
            client,
            referer: format!("{}{GRADE_PAGE}&{query}", client.origin),
        }
    }

    fn call(&self, path: &str, data: Value, extra: &[(&str, &str)]) -> Result<Value> {
        let mut headers = vec![
            ("Content-Type", "application/json; charset=UTF-8"),
            ("Accept", "application/json"),
            ("X-Requested-With", "XMLHttpRequest"),
            ("Origin", self.client.origin.as_str()),
            ("Referer", self.referer.as_str()),
        ];
        headers.extend_from_slice(extra);
        let reply = self
            .client
            .request(path, Some(data.to_string()), &headers)?;
        if reply.redirect() || matches!(reply.status, 401 | 403) {
            return Err(Error::Browser(
                "The district portal needs you to sign in again in the browser.".into(),
            ));
        }
        reply.check(false)?;
        Ok(reply.object())
    }

    fn service(&self, method: &str, data: Value) -> Result<Value> {
        let mut response = self.call(
            &format!("/service/PXP2Communication.asmx/{method}"),
            json!({"request":data}),
            &[("AGU", "0")],
        )?;
        let result = response["d"].take();
        if result.as_object().is_none_or(|d| d.is_empty())
            || !result["Error"].is_null() && result["Error"] != false
        {
            return Err(message(
                "Signed in, but the district portal could not load grades.",
            ));
        }
        Ok(result)
    }

    fn transfer(&self, key: &str, name: &str, method: &str, parameters: Value) -> Result<Value> {
        self.call(
            &format!("/api/GB/ClientSideData/Transfer?action={name}-{method}"),
            json!({
                "FriendlyName":name,"Method":method,"Parameters":parameters.to_string()
            }),
            &[("CURRENT_WEB_PORTAL", "StudentVUE"), ("FOCUS_KEY", key)],
        )
    }
}

fn selector(value: &str) -> Selector {
    Selector::parse(value).expect("valid selector")
}

fn login_form(
    html: &str,
    username: &str,
    password: &str,
) -> Option<(String, Vec<(String, String)>)> {
    let document = Html::parse_document(html);
    let input_selector = selector("input[name]:not([disabled]), button[name]:not([disabled])");
    for form in document.select(&selector("form")) {
        if !form
            .attr("method")
            .is_some_and(|method| method.eq_ignore_ascii_case("post"))
        {
            continue;
        }
        let mut users = Vec::new();
        let mut passwords = Vec::new();
        let mut fields = Vec::new();
        let mut submit = None;
        for entry in form.select(&input_selector) {
            let Some(name) = entry.attr("name").filter(|n| !n.is_empty()) else {
                continue;
            };
            let default = if entry.value().name() == "button" {
                "submit"
            } else {
                "text"
            };
            let kind = entry.attr("type").unwrap_or(default).to_ascii_lowercase();
            let value = entry.attr("value").unwrap_or_default();
            match kind.as_str() {
                "email" | "text" => users.push(name),
                "password" => passwords.push(name),
                "hidden" => fields.push((name.into(), value.into())),
                "submit" if submit.is_none() => submit = Some((name.into(), value.into())),
                _ => {}
            }
        }
        if let ([user], [pass]) = (&users[..], &passwords[..]) {
            fields.extend([
                ((*user).into(), username.into()),
                ((*pass).into(), password.into()),
            ]);
            fields.extend(submit);
            return Some((
                form.attr("action")
                    .filter(|a| !a.is_empty())
                    .unwrap_or(LOGIN_PAGE)
                    .into(),
                fields,
            ));
        }
    }
    None
}

fn portal_path(origin: &str, current: &str, target: &str) -> Option<String> {
    if target.is_empty() || target.contains('\\') {
        return None;
    }
    let base = Url::parse(&format!("{origin}{current}")).ok()?;
    let url = base.join(target).ok()?;
    if base.origin() != url.origin()
        || !url.username().is_empty()
        || url.password().is_some()
        || !url.path().starts_with('/')
        || url.path().starts_with("//")
    {
        return None;
    }
    let mut path = url.path().to_owned();
    if let Some(query) = url.query() {
        path.push('?');
        path.push_str(query);
    }
    Some(path)
}

fn script_object(html: &str, name: &str) -> Value {
    for (start, _) in html.match_indices(name) {
        let after = html[start + name.len()..].trim_start();
        if let Some(input) = after.strip_prefix('=') {
            let input = input.trim_start();
            if input.starts_with('{') {
                if let Some(Ok(value)) = serde_json::Deserializer::from_str(input)
                    .into_iter::<Value>()
                    .next()
                {
                    return value;
                }
            }
        }
    }
    Value::Null
}

fn portal_periods(focus: &Value) -> Vec<Choice> {
    let mut choices = Vec::<Choice>::new();
    for school in list(&focus["Schools"]) {
        for period in list(&school["GradingPeriods"]) {
            let group = text(&period["GU"]);
            if group.is_empty()
                || text(&period["OrgYearGU"]).is_empty()
                || period["schoolID"].is_null()
            {
                continue;
            }
            let context = first_text(&[
                &period["Name"],
                &period["GradingPeriodName"],
                &period["EndDate"],
                &school["Name"],
            ]);
            for mark in list(&period["MarkPeriods"]) {
                let id = text(&mark["GU"]);
                if id.is_empty() {
                    continue;
                }
                let mut name = first_text(&[&mark["Name"], &period["Name"]]);
                if name.is_empty() {
                    name = "Grading period".into();
                }
                let name_lower = name.to_ascii_lowercase();
                let semester = ["sem", "fall", "spring"]
                    .iter()
                    .any(|stem| name_lower.starts_with(stem))
                    || name_lower
                        .strip_prefix('s')
                        .and_then(|s| s.chars().next())
                        .is_some_and(|c| c.is_ascii_digit());
                let period_id = format!("portal:{group}/{id}");
                if choices.iter().any(|c| c.period.id == period_id) {
                    continue;
                }
                choices.push(Choice {
                    period: Period {
                        id: period_id,
                        name: portal_mark_label(&name, &context).0,
                        source: "Portal".into(),
                        context: context.clone(),
                        ..Period::default()
                    },
                    school_id: period["schoolID"].clone(),
                    org_year: period["OrgYearGU"].clone(),
                    group: group.clone(),
                    mark: id,
                    default_group: period["defaultFocus"].as_bool().unwrap_or(false),
                    semester,
                });
            }
        }
    }
    choices
}

fn chart_id(value: &str) -> String {
    value.trim().trim_matches(['{', '}']).to_ascii_lowercase()
}

fn published_class_charts(html: &str) -> Option<Charts> {
    static FLAG: OnceLock<Regex> = OnceLock::new();
    if !FLAG
        .get_or_init(|| {
            Regex::new(r"(?i)\bPXP\.ShowClassGrades\s*=\s*true\s*;").expect("valid chart flag")
        })
        .is_match(html)
    {
        return None;
    }
    let doc = Html::parse_document(html);
    let list_selector = selector("ul");
    let mark_selector = selector(".mark");
    let count_selector = selector(".mark-count");
    let row_selector = selector(".gb-class-row[data-guid]");
    let mut charts = HashMap::new();
    for row in doc.select(&row_selector) {
        let key = (
            chart_id(row.attr("data-guid").unwrap_or_default()),
            chart_id(row.attr("data-mark-gu").unwrap_or_default()),
        );
        for list in row.select(&list_selector) {
            if list
                .ancestors()
                .filter_map(scraper::ElementRef::wrap)
                .find(|e| {
                    e.value()
                        .has_class("gb-class-row", scraper::CaseSensitivity::CaseSensitive)
                })
                .is_none_or(|owner| owner.id() != row.id())
            {
                continue;
            }
            let mut entries = Vec::<Share>::new();
            for item in list.child_elements().filter(|e| e.value().name() == "li") {
                let Some(mark) = item.select(&mark_selector).next() else {
                    continue;
                };
                let Some(value) = item.select(&count_selector).next() else {
                    continue;
                };
                let mark: String = mark.text().collect();
                let value: String = value.text().collect();
                let Ok(share) = value.trim().parse::<u32>() else {
                    continue;
                };
                let mark = mark.trim();
                if !mark.is_empty() {
                    if let Some(existing) = entries.iter_mut().find(|s| s.mark == mark) {
                        existing.share = f64::from(share);
                    } else {
                        entries.push(Share {
                            mark: mark.into(),
                            share: f64::from(share),
                        });
                    }
                }
            }
            if entries.iter().any(|e| e.share > 0.) {
                charts.insert(key.clone(), entries);
            }
        }
    }
    Some(charts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_login_form_preserves_hidden_data_but_rejects_an_external_action() {
        let form = r#"<form method="post" action="https://outside.example/"><input type=hidden name=state value="a&amp;b"><input name=user><input name=pass type=password></form>"#;
        let (action, fields) = login_form(form, "student", "example&pass").unwrap();
        assert!(portal_path("https://school.example", LOGIN_PAGE, &action).is_none());
        assert_eq!(fields[0], ("state".into(), "a&b".into()));
        assert_eq!(fields[2], ("pass".into(), "example&pass".into()));
    }

    #[test]
    fn published_percentages_are_scoped_to_course_and_mark_period() {
        let html = r#"<script>PXP.ShowClassGrades = true;</script>
          <div class="gb-class-row" data-guid="{COURSE}" data-mark-gu="p3"><td><ul>
            <li><span class="mark">A</span><span class="mark-count">70</span></li>
            <li><span class="mark">B</span><span class="mark-count">29</span></li>
          </ul></td></div>
          <div class="gb-class-row" data-guid="COURSE" data-mark-gu="s1"><ul>
            <li><span class="mark">A</span><span class="mark-count">86</span></li>
          </ul></div>"#;
        let charts = published_class_charts(html).unwrap();
        assert_eq!(charts[&("course".into(), "p3".into())][1].share, 29.);
        assert_eq!(charts[&("course".into(), "s1".into())][0].share, 86.);
        assert!(published_class_charts(&html.replace("true;", "false;")).is_none());
    }
}
