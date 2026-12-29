//! Version ordering.

use std::cmp::Ordering;

/// Compare two versions by their runs of digits and letters. Digits compare as
/// numbers and sort after letters. Extra trailing digits make a version newer
/// and extra letters make it older, so 1.0rc1 < 1.0 < 1.0.1.
pub fn compare(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (segments(a).into_iter(), segments(b).into_iter());
    loop {
        let order = match (a.next(), b.next()) {
            (None, None) => return Ordering::Equal,
            (Some(rest), None) => extra(rest),
            (None, Some(rest)) => extra(rest).reverse(),
            (Some(a), Some(b)) => match (is_number(a), is_number(b)) {
                (true, true) => {
                    let (a, b) = (a.trim_start_matches('0'), b.trim_start_matches('0'));
                    a.len().cmp(&b.len()).then(a.cmp(b))
                }
                (false, false) => a.cmp(b),
                (a_number, b_number) => a_number.cmp(&b_number),
            },
        };
        if order != Ordering::Equal {
            return order;
        }
    }
}

fn extra(segment: &str) -> Ordering {
    if is_number(segment) { Ordering::Greater } else { Ordering::Less }
}

fn is_number(segment: &str) -> bool {
    segment.starts_with(|c: char| c.is_ascii_digit())
}

fn segments(version: &str) -> Vec<&str> {
    version
        .split(|c: char| !c.is_ascii_alphanumeric())
        .flat_map(|part| {
            part.as_bytes()
                .chunk_by(|a, b| a.is_ascii_digit() == b.is_ascii_digit())
                .map(|run| std::str::from_utf8(run).expect("the run is ASCII"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_versions() {
        let ordered = [
            "0.9", "0.23.1", "1.0alpha", "1.0rc1", "1.0rc2", "1.0", "1.0.1", "1.0.10", "1.1", "10",
        ];
        for (i, a) in ordered.iter().enumerate() {
            for (j, b) in ordered.iter().enumerate() {
                assert_eq!(compare(a, b), i.cmp(&j), "{a} vs {b}");
            }
        }
        assert_eq!(compare("1.01", "1.1"), Ordering::Equal);
    }
}
