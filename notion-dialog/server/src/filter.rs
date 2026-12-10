//! Database filters and sorts, applied on the server so the UI and an
//! MCP client see the same rows for a view.

use std::cmp::Ordering;

use serde_json::Value as Json;

use crate::model::{Property, plain};

fn text_of(value: &Json) -> String {
    match value {
        Json::Null => String::new(),
        Json::String(s) => plain(s),
        Json::Array(a) => a.iter().map(text_of).collect::<Vec<_>>().join(", "),
        Json::Object(o) => o.get("start").map(text_of).unwrap_or_default(),
        other => other.to_string(),
    }
}

fn is_empty(value: &Json) -> bool {
    match value {
        Json::Null => true,
        Json::String(s) => s.trim().is_empty(),
        Json::Array(a) => a.is_empty(),
        Json::Bool(b) => !b,
        _ => false,
    }
}

fn num(value: &Json) -> Option<f64> {
    match value {
        Json::Number(n) => n.as_f64(),
        Json::String(s) => s.trim().parse().ok(),
        Json::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// A comparable date key: `YYYY-MM-DD...` for stored dates, or the
/// millisecond timestamp rendered the same way for created/edited.
fn date_key(prop: &Property, value: &Json) -> Option<String> {
    match prop.kind.as_str() {
        "created_time" | "last_edited_time" => value.as_i64().map(ms_to_date),
        _ => match value {
            Json::Object(o) => o.get("start").and_then(Json::as_str).map(str::to_owned),
            Json::String(s) if !s.is_empty() => Some(s.clone()),
            _ => None,
        },
    }
}

pub fn ms_to_date(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    let rem = ms.rem_euclid(86_400_000) / 60_000;
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}", rem / 60, rem % 60)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn resolve_date(arg: &str) -> String {
    let now = crate::model::now_ms() as i64;
    let day = 86_400_000;
    let at = |offset: i64| ms_to_date(now + offset * day)[..10].to_string();
    match arg {
        "today" => at(0),
        "tomorrow" => at(1),
        "yesterday" => at(-1),
        "one_week_ago" => at(-7),
        "one_week_from_now" => at(7),
        "one_month_ago" => at(-30),
        "one_month_from_now" => at(30),
        other => other.to_string(),
    }
}

/// Whether `value` (a row's value for `prop`) passes `filter`, which is
/// `{ property, op, value }`.
pub fn matches(prop: &Property, value: &Json, filter: &Json) -> bool {
    let op = filter["op"].as_str().unwrap_or("contains");
    let arg = &filter["value"];
    match op {
        "is_empty" => return is_empty(value),
        "is_not_empty" => return !is_empty(value),
        _ => {}
    }
    // A filter still waiting for its value keeps every row, as an
    // incomplete filter does in the UI.
    if prop.kind != "checkbox" && is_empty(arg) {
        return true;
    }
    match prop.kind.as_str() {
        "checkbox" => {
            let want = match arg {
                Json::Bool(b) => *b,
                Json::String(s) => s == "true" || s == "checked",
                _ => true,
            };
            let have = value.as_bool().unwrap_or(false);
            match op {
                "not_equals" => have != want,
                "unchecked" => !have,
                "checked" => have,
                _ => have == want,
            }
        }
        "number" => {
            let (Some(a), Some(b)) = (num(value), num(arg)) else {
                return op == "not_equals";
            };
            match op {
                "equals" => a == b,
                "not_equals" => a != b,
                "gt" => a > b,
                "gte" => a >= b,
                "lt" => a < b,
                "lte" => a <= b,
                _ => false,
            }
        }
        "date" | "created_time" | "last_edited_time" => {
            let Some(have) = date_key(prop, value) else {
                return false;
            };
            let want = resolve_date(arg.as_str().unwrap_or("today"));
            let have = &have[..have.len().min(want.len().max(10))];
            match op {
                "equals" => have.starts_with(&want[..want.len().min(10)]),
                "before" => have < want.as_str(),
                "after" => have > want.as_str() && !have.starts_with(&want),
                "on_or_before" => have <= want.as_str() || have.starts_with(&want),
                "on_or_after" => have >= want.as_str(),
                "not_equals" => !have.starts_with(&want),
                _ => false,
            }
        }
        "multi_select" | "relation" => {
            let have: Vec<String> = value
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_lowercase))
                        .collect()
                })
                .unwrap_or_default();
            let wants: Vec<String> = match arg {
                Json::Array(a) => a
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_lowercase))
                    .collect(),
                Json::String(s) => vec![s.to_lowercase()],
                _ => vec![],
            };
            let any = wants.iter().any(|w| have.contains(w));
            match op {
                "not_contains" | "not_equals" => !any,
                _ => any,
            }
        }
        _ => {
            let have = text_of(value).to_lowercase();
            let want = match arg {
                Json::Array(a) => {
                    // "is any of" for select and status.
                    let any = a
                        .iter()
                        .filter_map(Json::as_str)
                        .any(|w| have == w.to_lowercase());
                    return if op == "not_equals" { !any } else { any };
                }
                other => text_of(other).to_lowercase(),
            };
            match op {
                "equals" => have == want,
                "not_equals" => have != want,
                "contains" => have.contains(&want),
                "not_contains" => !have.contains(&want),
                "starts_with" => have.starts_with(&want),
                "ends_with" => have.ends_with(&want),
                _ => have.contains(&want),
            }
        }
    }
}

/// Ascending order of two values of `prop`; empty values sort last.
pub fn compare(prop: &Property, a: &Json, b: &Json) -> Ordering {
    match (
        is_empty(a) && prop.kind != "checkbox",
        is_empty(b) && prop.kind != "checkbox",
    ) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        _ => {}
    }
    match prop.kind.as_str() {
        "number" | "formula" if num(a).is_some() && num(b).is_some() => {
            num(a).partial_cmp(&num(b)).unwrap_or(Ordering::Equal)
        }
        "checkbox" => a
            .as_bool()
            .unwrap_or(false)
            .cmp(&b.as_bool().unwrap_or(false)),
        "created_time" | "last_edited_time" => a.as_i64().cmp(&b.as_i64()),
        "date" => date_key(prop, a).cmp(&date_key(prop, b)),
        "select" | "status" => {
            let pos = |v: &Json| {
                prop.options
                    .iter()
                    .position(|o| o["name"] == *v)
                    .unwrap_or(usize::MAX)
            };
            pos(a).cmp(&pos(b))
        }
        _ => text_of(a).to_lowercase().cmp(&text_of(b).to_lowercase()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn prop(kind: &str) -> Property {
        Property {
            id: "p".into(),
            name: "P".into(),
            kind: kind.into(),
            order: "a".into(),
            options: vec![json!({"name": "Low"}), json!({"name": "High"})],
            format: None,
            formula: None,
            relation: None,
        }
    }

    #[test]
    fn it_keeps_every_row_while_a_filter_has_no_value() {
        assert!(matches(
            &prop("select"),
            &json!("Low"),
            &json!({"op": "equals", "value": ""})
        ));
        assert!(matches(
            &prop("text"),
            &json!(null),
            &json!({"op": "contains"})
        ));
        assert!(!matches(
            &prop("select"),
            &json!("Low"),
            &json!({"op": "equals", "value": "High"})
        ));
    }

    #[test]
    fn it_filters_by_type() {
        assert!(matches(
            &prop("text"),
            &json!("Hello **world**"),
            &json!({"op": "contains", "value": "hello world"})
        ));
        assert!(matches(
            &prop("number"),
            &json!(5.0),
            &json!({"op": "gt", "value": 3})
        ));
        assert!(!matches(
            &prop("number"),
            &json!(2.0),
            &json!({"op": "gt", "value": 3})
        ));
        assert!(matches(
            &prop("multi_select"),
            &json!(["a", "b"]),
            &json!({"op": "contains", "value": "B"})
        ));
        assert!(matches(
            &prop("checkbox"),
            &json!(true),
            &json!({"op": "equals", "value": true})
        ));
        assert!(matches(
            &prop("date"),
            &json!({"start": "2026-01-02"}),
            &json!({"op": "before", "value": "2026-02-01"})
        ));
        assert!(matches(
            &prop("select"),
            &Json::Null,
            &json!({"op": "is_empty"})
        ));
        assert!(matches(
            &prop("select"),
            &json!("High"),
            &json!({"op": "equals", "value": ["Low", "High"]})
        ));
    }

    #[test]
    fn it_sorts_select_by_option_order_and_empties_last() {
        let p = prop("select");
        assert_eq!(compare(&p, &json!("Low"), &json!("High")), Ordering::Less);
        assert_eq!(compare(&p, &Json::Null, &json!("High")), Ordering::Greater);
    }

    #[test]
    fn it_renders_dates() {
        assert_eq!(ms_to_date(0), "1970-01-01T00:00");
        assert_eq!(&ms_to_date(1_780_000_000_000)[..10], "2026-05-28");
    }
}
