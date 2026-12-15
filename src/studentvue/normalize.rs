use std::collections::HashMap;

use serde_json::Value;

use super::{fields, first_text, list, numeric, text};
use crate::{
    display::points_text,
    error::{Error, Result},
    model::{Assignment, Category, Course, Gradebook, Period},
};

fn rows<'a>(value: &'a Value, wrapper: &str) -> Vec<&'a Value> {
    if let Some(items) = value.as_array() {
        if let Some(inner) = items.first().and_then(Value::as_object).and_then(|map| {
            map.iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(wrapper))
                .map(|(_, inner)| inner)
        }) {
            return list(inner).collect();
        }
    }
    list(value).collect()
}

pub fn assignment_title(value: &Value) -> String {
    [&value["title"], &value["measure"]]
        .into_iter()
        .map(|entry| text(entry).trim().to_owned())
        .find(|name| !name.is_empty())
        .unwrap_or_default()
}

pub fn course_item_titles(content: &Value) -> HashMap<String, String> {
    let mut titles = HashMap::new();
    for entry in list(&content["responseData"]["data"]) {
        let items: Vec<_> = if let Some(items) = entry.get("items") {
            list(items).collect()
        } else {
            vec![entry]
        };
        for item in items {
            let id = text(&item["itemID"]);
            let title = assignment_title(item);
            if !id.is_empty() && !title.is_empty() && item["itemType"] == "GradeBookItem" {
                titles.insert(id, title);
            }
        }
    }
    titles
}

pub fn portal_categories(data: &Value) -> Vec<Category> {
    let weighted = data["isAssignmentWeightingOn"].as_bool().unwrap_or(false);
    let definitions: Vec<_> = list(&data["measureTypes"])
        .map(|item| (text(&item["id"]), item))
        .collect();
    let mut categories = Vec::new();
    let mut seen = HashMap::<String, usize>::new();
    for summary in list(&data["measureTypeGrades"]) {
        let key = text(&summary["measureTypeId"]);
        let definition = definitions
            .iter()
            .find(|(id, _)| *id == key)
            .map(|(_, item)| *item)
            .unwrap_or(&Value::Null);
        let name = first_text(&[&definition["name"], &summary["measureTypeName"]])
            .trim()
            .to_owned();
        if name.is_empty() || key.is_empty() {
            continue;
        }
        let category = Category {
            name,
            weight: if weighted {
                numeric(&definition["weight"]).or_else(|| numeric(&summary["measureTypeWeight"]))
            } else {
                None
            },
            points: numeric(&summary["points"]),
            possible: numeric(&summary["pointsPossible"]),
        };
        if let Some(index) = seen.get(&key) {
            categories[*index] = category;
        } else {
            seen.insert(key, categories.len());
            categories.push(category);
        }
    }
    if weighted {
        for (key, definition) in definitions {
            let name = text(&definition["name"]).trim().to_owned();
            let weight = numeric(&definition["weight"]);
            if !key.is_empty()
                && !name.is_empty()
                && weight.is_some_and(|w| w > 0.)
                && !seen.contains_key(&key)
            {
                seen.insert(key, categories.len());
                categories.push(Category {
                    name,
                    weight,
                    ..Category::default()
                });
            }
        }
    }
    categories
}

fn summary_rows(raw: &Value, out: &mut Vec<Category>) {
    if let Some(items) = raw.as_array() {
        for item in items {
            summary_rows(item, out);
        }
        return;
    }
    let row = fields(raw);
    let name = text(&row["type"]).trim().to_owned();
    if !name.is_empty() && !name.eq_ignore_ascii_case("total") {
        out.push(Category {
            name,
            weight: numeric(&row["weight"]),
            points: numeric(&row["points"]),
            possible: numeric(&row["pointspossible"]),
        });
    }
    for key in [
        "assignmentgradecalc",
        "assignmentgradecalcs",
        "gradecalc",
        "gradecalcs",
    ] {
        if let Some(value) = row.get(key) {
            summary_rows(value, out);
        }
    }
}

pub fn date(value: &Value) -> String {
    text(value).split('T').next().unwrap_or_default().into()
}

pub fn normalize_gradebook(raw: &Value, requested: Option<&Period>) -> Result<Gradebook> {
    let raw = fields(raw);
    let current = &raw["reportingperiod"];
    let current = fields(
        current
            .as_array()
            .and_then(|a| a.first())
            .unwrap_or(current),
    );
    let mut book = Gradebook {
        period: text(&current["gradeperiod"]),
        ..Gradebook::default()
    };
    for item in rows(&raw["reportingperiods"], "reportperiod") {
        let item = fields(item);
        let index = text(&item["index"]);
        if index.is_empty() {
            continue;
        }
        let mut name = text(&item["gradeperiod"]);
        if name.is_empty() {
            name = format!("Period {index}");
        }
        let start = text(&item["startdate"]);
        let end = text(&item["enddate"]);
        let context = [start.as_str(), end.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" – ");
        let period = Period {
            id: format!("api:{index}:{start}"),
            name,
            source: "API".into(),
            context,
            request: index.clone(),
        };
        let current_index = text(&current["index"]);
        let current_start = text(&current["startdate"]);
        if current_index == index
            || (current_index.is_empty()
                && period.name == book.period
                && (current_start.is_empty() || current_start == start))
        {
            book.period_id = period.id.clone();
        }
        book.periods.push(period);
    }
    if let Some(period) = requested {
        if (!book.period_id.is_empty() && book.period_id != period.id)
            || (!book.period.is_empty() && book.period != period.name)
        {
            return Err(Error::PeriodUnavailable);
        }
        book.period_id.clone_from(&period.id);
        if book.period.is_empty() {
            book.period.clone_from(&period.name);
        }
    }
    for item in rows(&raw["courses"], "course") {
        let course = fields(item);
        let name = first_text(&[&course["title"], &course["coursename"]]);
        let name = if name.is_empty() { "Course" } else { &name };
        let mut marks = rows(&course["marks"], "mark");
        if marks.is_empty() {
            marks.push(&Value::Null);
        }
        for item in &marks {
            let mark = fields(item);
            let mark_name = text(&mark["markname"]);
            let title = if marks.len() > 1 && !mark_name.is_empty() {
                format!("{name} ({mark_name})")
            } else {
                name.into()
            };
            let letter = text(&mark["calculatedscorestring"]);
            let percent = numeric(&mark["calculatedscoreraw"])
                .filter(|value| *value != 0. || (!letter.is_empty() && !letter.starts_with("N/A")));
            let mut categories = Vec::new();
            summary_rows(&mark["gradecalculationsummary"], &mut categories);
            if !categories.iter().any(|c| c.weight.is_some_and(|w| w > 0.)) {
                for category in &mut categories {
                    category.weight = None;
                }
            }
            let assignments = rows(&mark["assignments"], "assignment")
                .into_iter()
                .map(|entry| {
                    let assignment = fields(entry);
                    let mut title = first_text(&[&assignment["measure"], &assignment["title"]]);
                    if title.is_empty() {
                        title = "Assignment".into();
                    }
                    let mut score = first_text(&[
                        &assignment["displayscore"],
                        &assignment["points"],
                        &assignment["score"],
                    ]);
                    if score.is_empty() {
                        score = points_text(
                            numeric(&assignment["point"]),
                            numeric(&assignment["pointpossible"]),
                        );
                    }
                    Assignment {
                        title,
                        score,
                        date: date(&assignment["duedate"]),
                        ..Assignment::default()
                    }
                })
                .collect();
            book.courses.push(Course {
                title,
                teacher: text(&course["staff"]),
                letter,
                percent,
                assignments,
                categories: Some(categories),
                class_distribution: None,
            });
        }
    }
    Ok(book)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_titles_only_use_gradebook_items() {
        let payload = serde_json::json!({"responseData":{"data":[{"items":[
            {"itemID":"12","itemType":"CalendarEvent","title":"Other"},
            {"itemID":"12","itemType":"GradeBookItem","title":"Motion and Energy Lab"}
        ]}]}});
        assert_eq!(course_item_titles(&payload)["12"], "Motion and Energy Lab");
    }

    #[test]
    fn keeps_weighted_categories_with_no_scores() {
        let payload = serde_json::json!({
            "isAssignmentWeightingOn": true,
            "measureTypes": [{"id":1,"name":"Tests","weight":80},{"id":2,"name":"Final","weight":20}],
            "measureTypeGrades": [{"measureTypeId":"1","points":0,"pointsPossible":40,"measureTypeWeight":100}]
        });
        let categories = portal_categories(&payload);
        assert_eq!(categories.len(), 2);
        assert_eq!(
            (categories[0].weight, categories[0].points),
            (Some(80.), Some(0.))
        );
        assert_eq!(
            (categories[1].weight, categories[1].points),
            (Some(20.), None)
        );
    }
}
