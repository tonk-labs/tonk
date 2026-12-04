//! Fractional ordering keys: strings over `0-9a-z` that sort
//! lexicographically, so a block moves between two siblings by writing one
//! new key, never renumbering the rest.

const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
const BASE: usize = 36;

fn digit(c: u8) -> usize {
    DIGITS.iter().position(|d| *d == c).unwrap_or(0)
}

/// A key strictly between `a` and `b`. `None` stands for the start or
/// the end of the list.
pub fn between(a: Option<&str>, b: Option<&str>) -> String {
    let a = a.unwrap_or("");
    match b {
        Some(b) if !a.is_empty() && a >= b => midpoint(a, None),
        _ => midpoint(a, b),
    }
}

fn midpoint(a: &str, b: Option<&str>) -> String {
    let ab = a.as_bytes();
    if let Some(b) = b {
        let bb = b.as_bytes();
        let mut n = 0;
        while n < bb.len() && ab.get(n).copied().unwrap_or(b'0') == bb[n] {
            n += 1;
        }
        if n > 0 {
            let rest_a = if n < a.len() { &a[n..] } else { "" };
            return format!("{}{}", &b[..n], midpoint(rest_a, Some(&b[n..])));
        }
    }
    let da = ab.first().map(|c| digit(*c)).unwrap_or(0);
    let db = b
        .and_then(|b| b.as_bytes().first())
        .map(|c| digit(*c))
        .unwrap_or(BASE);
    if db - da > 1 {
        let mid = (da + db) / 2;
        return (DIGITS[mid] as char).to_string();
    }
    if let Some(b) = b
        && b.len() > 1
    {
        return b[..1].to_string();
    }
    let rest_a = if a.len() > 1 { &a[1..] } else { "" };
    format!("{}{}", DIGITS[da] as char, midpoint(rest_a, None))
}

/// `count` keys in order, spread after `after`.
pub fn sequence(after: Option<&str>, before: Option<&str>, count: usize) -> Vec<String> {
    let mut keys = Vec::with_capacity(count);
    let mut last = after.map(str::to_owned);
    for _ in 0..count {
        let key = between(last.as_deref(), before);
        last = Some(key.clone());
        keys.push(key);
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_orders_keys_between_neighbours() {
        let first = between(None, None);
        let after = between(Some(&first), None);
        let before = between(None, Some(&first));
        assert!(before < first && first < after);
        let mid = between(Some(&first), Some(&after));
        assert!(first < mid && mid < after);
    }

    #[test]
    fn it_survives_repeated_inserts_at_one_spot() {
        let low = between(None, None);
        let mut high = between(Some(&low), None);
        for _ in 0..500 {
            let mid = between(Some(&low), Some(&high));
            assert!(low < mid && mid < high, "{low} < {mid} < {high}");
            assert!(!mid.ends_with('0'));
            high = mid;
        }
        let mut low = between(None, None);
        let high = between(Some(&low), None);
        for _ in 0..500 {
            let mid = between(Some(&low), Some(&high));
            assert!(low < mid && mid < high, "{low} < {mid} < {high}");
            low = mid;
        }
    }

    #[test]
    fn it_prepends_repeatedly() {
        let mut first = between(None, None);
        for _ in 0..300 {
            let next = between(None, Some(&first));
            assert!(next < first, "{next} < {first}");
            first = next;
        }
    }

    #[test]
    fn it_makes_sequences_in_order() {
        let keys = sequence(None, None, 50);
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted);
    }
}
