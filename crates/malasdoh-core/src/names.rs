//! Names in the order people count: web-2 before web-10.

/// A key to sort names by: no difference between capitals and small letters,
/// and numbers in them by their size.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct NameKey(Vec<(String, u64)>, String);

pub fn name_key(name: &str) -> NameKey {
    let lower = name.to_lowercase();
    let mut parts = Vec::new();
    let mut rest = lower.as_str();
    while !rest.is_empty() {
        let digits = rest.find(|c: char| c.is_ascii_digit()).unwrap_or(rest.len());
        let (text, from) = rest.split_at(digits);
        let end = from.find(|c: char| !c.is_ascii_digit()).unwrap_or(from.len());
        let (number, after) = from.split_at(end);
        // Too long for a number: the largest, then by the text as a whole.
        parts.push((text.to_string(), if number.is_empty() { 0 } else { number.parse().unwrap_or(u64::MAX) }));
        rest = after;
    }
    NameKey(parts, lower)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_go_by_their_size() {
        let sorted = |names: &[&str]| {
            let mut v: Vec<String> = names.iter().map(|n| n.to_string()).collect();
            v.sort_by_key(|n| name_key(n));
            v
        };
        assert_eq!(sorted(&["web-10", "web-2", "Web-1", "db-3"]), ["db-3", "Web-1", "web-2", "web-10"]);
        assert_eq!(sorted(&["app.log.10.gz", "app.log", "app.log.2.gz"]), ["app.log", "app.log.2.gz", "app.log.10.gz"]);
        assert_eq!(sorted(&["10.0.0.10", "10.0.0.9", "9.0.0.1"]), ["9.0.0.1", "10.0.0.9", "10.0.0.10"]);
        assert_eq!(sorted(&["a01", "a1", ""]), ["", "a01", "a1"]);
        assert_eq!(sorted(&["x99999999999999999999999", "x5"]), ["x5", "x99999999999999999999999"]);
    }
}
