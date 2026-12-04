//! A small formula language for formula properties:
//!
//! `prop("Price") * prop("Qty")`, `if(prop("Done"), "✅", "⏳")`,
//! `concat(prop("Name"), " - ", format(prop("Score")))`.
//!
//! Operators: `+ - * / %`, comparisons `== != > >= < <=`, `and`, `or`,
//! `not`. Functions: if, concat, length, lower, upper, contains, replace,
//! round, floor, ceil, abs, min, max, sqrt, pow, empty, format, toNumber,
//! now, today, dateBetween, year, month, day.

use serde_json::{Map, Value as Json, json};

use crate::model::{Property, format_number, plain};

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Str(String),
    Ident(String),
    Op(String),
    LParen,
    RParen,
    Comma,
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c.is_ascii_digit()
            || (c == '.' && chars.get(i + 1).is_some_and(|d| d.is_ascii_digit()))
        {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                i += 1;
            }
            let text: String = chars[start..i].iter().collect();
            out.push(Tok::Num(
                text.parse().map_err(|_| format!("bad number {text}"))?,
            ));
        } else if c == '"' || c == '\'' {
            let quote = c;
            i += 1;
            let mut text = String::new();
            while i < chars.len() && chars[i] != quote {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 1;
                }
                text.push(chars[i]);
                i += 1;
            }
            if i >= chars.len() {
                return Err("unterminated string".into());
            }
            i += 1;
            out.push(Tok::Str(text));
        } else if c.is_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            out.push(Tok::Ident(chars[start..i].iter().collect()));
        } else if c == '(' {
            out.push(Tok::LParen);
            i += 1;
        } else if c == ')' {
            out.push(Tok::RParen);
            i += 1;
        } else if c == ',' {
            out.push(Tok::Comma);
            i += 1;
        } else {
            let two: String = chars[i..(i + 2).min(chars.len())].iter().collect();
            if ["==", "!=", ">=", "<=", "&&", "||"].contains(&two.as_str()) {
                out.push(Tok::Op(two));
                i += 2;
            } else if "+-*/%><!".contains(c) {
                out.push(Tok::Op(c.to_string()));
                i += 1;
            } else {
                return Err(format!("unexpected {c}"));
            }
        }
    }
    Ok(out)
}

struct Parser<'a> {
    toks: Vec<Tok>,
    pos: usize,
    props: &'a [Property],
    values: &'a Map<String, Json>,
}

fn truthy(v: &Json) -> bool {
    match v {
        Json::Null => false,
        Json::Bool(b) => *b,
        Json::Number(n) => n.as_f64() != Some(0.0),
        Json::String(s) => !s.is_empty(),
        Json::Array(a) => !a.is_empty(),
        Json::Object(_) => true,
    }
}

fn to_num(v: &Json) -> f64 {
    match v {
        Json::Number(n) => n.as_f64().unwrap_or(0.0),
        Json::String(s) => s.trim().parse().unwrap_or(0.0),
        Json::Bool(b) => f64::from(u8::from(*b)),
        _ => 0.0,
    }
}

fn to_str(v: &Json) -> String {
    match v {
        Json::Null => String::new(),
        Json::String(s) => plain(s),
        Json::Number(n) => format_number(n.as_f64().unwrap_or(0.0)),
        Json::Bool(b) => b.to_string(),
        Json::Array(a) => a.iter().map(to_str).collect::<Vec<_>>().join(", "),
        Json::Object(o) => o.get("start").map(to_str).unwrap_or_default(),
    }
}

fn num(f: f64) -> Json {
    if f.is_finite() { json!(f) } else { Json::Null }
}

fn date_ms(v: &Json) -> Option<i64> {
    let s = match v {
        Json::Number(n) => return n.as_i64(),
        Json::Object(o) => o.get("start")?.as_str()?.to_string(),
        Json::String(s) => s.clone(),
        _ => return None,
    };
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let m: i64 = s.get(5..7)?.parse().ok()?;
    let d: i64 = s.get(8..10)?.parse().ok()?;
    let (yy, mm) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * mm + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400_000)
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.pos).cloned();
        self.pos += 1;
        t
    }

    fn expect(&mut self, t: Tok) -> Result<(), String> {
        match self.next() {
            Some(x) if x == t => Ok(()),
            other => Err(format!("expected {t:?}, found {other:?}")),
        }
    }

    fn binary_op(&self) -> Option<(String, u8)> {
        match self.peek()? {
            Tok::Op(o) => Some((
                o.clone(),
                match o.as_str() {
                    "||" => 1,
                    "&&" => 2,
                    "==" | "!=" => 3,
                    ">" | ">=" | "<" | "<=" => 4,
                    "+" | "-" => 5,
                    "*" | "/" | "%" => 6,
                    _ => return None,
                },
            )),
            Tok::Ident(w) if w == "or" => Some(("||".into(), 1)),
            Tok::Ident(w) if w == "and" => Some(("&&".into(), 2)),
            _ => None,
        }
    }

    fn expr(&mut self, min: u8) -> Result<Json, String> {
        let mut left = self.unary()?;
        while let Some((op, prec)) = self.binary_op() {
            if prec < min {
                break;
            }
            self.pos += 1;
            let right = self.expr(prec + 1)?;
            left = match op.as_str() {
                "+" => {
                    if left.is_string() || right.is_string() {
                        json!(format!("{}{}", to_str(&left), to_str(&right)))
                    } else {
                        num(to_num(&left) + to_num(&right))
                    }
                }
                "-" => num(to_num(&left) - to_num(&right)),
                "*" => num(to_num(&left) * to_num(&right)),
                "/" => num(to_num(&left) / to_num(&right)),
                "%" => num(to_num(&left) % to_num(&right)),
                "==" => json!(to_str(&left) == to_str(&right)),
                "!=" => json!(to_str(&left) != to_str(&right)),
                ">" => json!(to_num(&left) > to_num(&right)),
                ">=" => json!(to_num(&left) >= to_num(&right)),
                "<" => json!(to_num(&left) < to_num(&right)),
                "<=" => json!(to_num(&left) <= to_num(&right)),
                "&&" => json!(truthy(&left) && truthy(&right)),
                "||" => json!(truthy(&left) || truthy(&right)),
                _ => return Err(format!("unknown operator {op}")),
            };
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<Json, String> {
        match self.peek() {
            Some(Tok::Op(o)) if o == "-" => {
                self.pos += 1;
                Ok(num(-to_num(&self.unary()?)))
            }
            Some(Tok::Op(o)) if o == "!" => {
                self.pos += 1;
                Ok(json!(!truthy(&self.unary()?)))
            }
            Some(Tok::Ident(w)) if w == "not" => {
                self.pos += 1;
                Ok(json!(!truthy(&self.unary()?)))
            }
            _ => self.primary(),
        }
    }

    fn args(&mut self) -> Result<Vec<Json>, String> {
        self.expect(Tok::LParen)?;
        let mut args = Vec::new();
        if self.peek() == Some(&Tok::RParen) {
            self.pos += 1;
            return Ok(args);
        }
        loop {
            args.push(self.expr(0)?);
            match self.next() {
                Some(Tok::Comma) => continue,
                Some(Tok::RParen) => break,
                other => return Err(format!("expected , or ) but found {other:?}")),
            }
        }
        Ok(args)
    }

    fn primary(&mut self) -> Result<Json, String> {
        match self.next() {
            Some(Tok::Num(n)) => Ok(num(n)),
            Some(Tok::Str(s)) => Ok(json!(s)),
            Some(Tok::LParen) => {
                let v = self.expr(0)?;
                self.expect(Tok::RParen)?;
                Ok(v)
            }
            Some(Tok::Ident(name)) => match name.as_str() {
                "true" => Ok(json!(true)),
                "false" => Ok(json!(false)),
                "pi" => Ok(num(std::f64::consts::PI)),
                _ => {
                    let args = self.args()?;
                    self.call(&name, args)
                }
            },
            other => Err(format!("unexpected {other:?}")),
        }
    }

    fn call(&self, name: &str, a: Vec<Json>) -> Result<Json, String> {
        let arg = |i: usize| a.get(i).cloned().unwrap_or(Json::Null);
        Ok(match name {
            "prop" => {
                let key = to_str(&arg(0));
                let prop = self
                    .props
                    .iter()
                    .find(|p| p.name.eq_ignore_ascii_case(&key) || p.id == key)
                    .ok_or_else(|| format!("no property {key}"))?;
                if prop.kind == "formula" {
                    return Err("a formula cannot read another formula".into());
                }
                self.values.get(&prop.id).cloned().unwrap_or(Json::Null)
            }
            "if" => {
                if truthy(&arg(0)) {
                    arg(1)
                } else {
                    arg(2)
                }
            }
            "concat" => json!(a.iter().map(to_str).collect::<String>()),
            "length" => match arg(0) {
                Json::Array(l) => num(l.len() as f64),
                v => num(to_str(&v).chars().count() as f64),
            },
            "lower" => json!(to_str(&arg(0)).to_lowercase()),
            "upper" => json!(to_str(&arg(0)).to_uppercase()),
            "contains" => json!(to_str(&arg(0)).contains(&to_str(&arg(1)))),
            "replace" => json!(to_str(&arg(0)).replace(&to_str(&arg(1)), &to_str(&arg(2)))),
            "round" => {
                let places = to_num(&arg(1)) as i32;
                let f = 10f64.powi(places);
                num((to_num(&arg(0)) * f).round() / f)
            }
            "floor" => num(to_num(&arg(0)).floor()),
            "ceil" => num(to_num(&arg(0)).ceil()),
            "abs" => num(to_num(&arg(0)).abs()),
            "sqrt" => num(to_num(&arg(0)).sqrt()),
            "pow" => num(to_num(&arg(0)).powf(to_num(&arg(1)))),
            "min" => num(a.iter().map(to_num).fold(f64::INFINITY, f64::min)),
            "max" => num(a.iter().map(to_num).fold(f64::NEG_INFINITY, f64::max)),
            "sum" => num(a.iter().map(to_num).sum()),
            "empty" => json!(!truthy(&arg(0))),
            "format" => json!(to_str(&arg(0))),
            "toNumber" => num(to_num(&arg(0))),
            "now" => json!(crate::model::now_ms() as i64),
            "today" => json!(&crate::filter::ms_to_date(crate::model::now_ms() as i64)[..10]),
            "dateBetween" => {
                let (Some(x), Some(y)) = (date_ms(&arg(0)), date_ms(&arg(1))) else {
                    return Ok(Json::Null);
                };
                let diff = (x - y) as f64;
                let unit = to_str(&arg(2));
                num((diff
                    / match unit.as_str() {
                        "weeks" => 604_800_000.0,
                        "hours" => 3_600_000.0,
                        "minutes" => 60_000.0,
                        "months" => 2_629_800_000.0,
                        "years" => 31_557_600_000.0,
                        _ => 86_400_000.0,
                    })
                .trunc())
            }
            "year" | "month" | "day" => {
                let Some(ms) = date_ms(&arg(0)) else {
                    return Ok(Json::Null);
                };
                let d = crate::filter::ms_to_date(ms);
                let (s, e) = match name {
                    "year" => (0, 4),
                    "month" => (5, 7),
                    _ => (8, 10),
                };
                num(d[s..e].parse::<f64>().unwrap_or(0.0))
            }
            _ => return Err(format!("unknown function {name}")),
        })
    }
}

/// The value of `formula` for a row whose other values are `values`.
/// An error evaluates to `{ "error": "..." }`.
pub fn evaluate(formula: &str, props: &[Property], values: &Map<String, Json>) -> Json {
    if formula.trim().is_empty() {
        return Json::Null;
    }
    let toks = match lex(formula) {
        Ok(t) => t,
        Err(e) => return json!({ "error": e }),
    };
    let mut parser = Parser {
        toks,
        pos: 0,
        props,
        values,
    };
    match parser.expr(0) {
        Ok(v) if parser.pos >= parser.toks.len() => v,
        Ok(_) => json!({ "error": "unexpected text after the formula" }),
        Err(e) => json!({ "error": e }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props() -> Vec<Property> {
        ["Price", "Qty", "Done", "Name", "Due"]
            .iter()
            .enumerate()
            .map(|(i, n)| Property {
                id: format!("p{i}"),
                name: n.to_string(),
                kind: "text".into(),
                order: "a".into(),
                options: vec![],
                format: None,
                formula: None,
                relation: None,
            })
            .collect()
    }

    fn values() -> Map<String, Json> {
        let mut m = Map::new();
        m.insert("p0".into(), json!(2.5));
        m.insert("p1".into(), json!(4.0));
        m.insert("p2".into(), json!(true));
        m.insert("p3".into(), json!("Widget"));
        m.insert("p4".into(), json!({"start": "2026-12-10"}));
        m
    }

    #[test]
    fn it_evaluates_arithmetic_and_functions() {
        let p = props();
        let v = values();
        assert_eq!(
            evaluate(r#"prop("Price") * prop("Qty")"#, &p, &v),
            json!(10.0)
        );
        assert_eq!(
            evaluate(r#"if(prop("Done"), "yes", "no")"#, &p, &v),
            json!("yes")
        );
        assert_eq!(
            evaluate(r#"concat(upper(prop("Name")), "!")"#, &p, &v),
            json!("WIDGET!")
        );
        assert_eq!(evaluate("1 + 2 * 3 > 6 and not false", &p, &v), json!(true));
        assert_eq!(
            evaluate(r#"dateBetween(prop("Due"), "2026-12-04", "days")"#, &p, &v),
            json!(6.0)
        );
        assert_eq!(evaluate(r#"month(prop("Due"))"#, &p, &v), json!(12.0));
        assert!(evaluate("prop(\"Nope\")", &p, &v).get("error").is_some());
    }
}
