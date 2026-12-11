//! Which branches a branch protection rule is for, by the pattern it names
//! them with: GitHub's `fnmatch`, where `*` stands for anything within one
//! part of a name, `**/` for any parts, `?` for a character, and `[a-z]` for
//! one of several.
//!
//! What is asked is whether a branch may be pushed to, so where the pattern's
//! own words leave room this takes it to be for more branches rather than
//! fewer: a `**` is for anything at all, and a leading dot needs no naming.

/// Whether `pattern` is for the branch `name`.
pub(super) fn is_for(pattern: &str, name: &str) -> bool {
    let pattern = pattern.chars().collect::<Vec<_>>();
    let name = name.chars().collect::<Vec<_>>();
    // Whether the pattern from each place on is for what is left of the name,
    // worked out from its end, so that no pattern takes long to read.
    let mut after: Vec<Vec<bool>> = vec![Vec::new(); pattern.len() + 1];
    after[pattern.len()] = (0..=name.len()).map(|at| at == name.len()).collect();
    for from in (0..pattern.len()).rev() {
        after[from] = vec![false; name.len() + 1];
        for at in (0..=name.len()).rev() {
            let next = name.get(at).copied();
            let matched = match pattern[from] {
                '*' if pattern.get(from + 1) == Some(&'*') => {
                    // `**/` is for no part at all, too.
                    let rest = from + 2;
                    let none = pattern.get(rest) == Some(&'/') && after[rest + 1][at];
                    none || after[rest][at] || (next.is_some() && after[from][at + 1])
                }
                '*' => {
                    after[from + 1][at]
                        || (next.is_some_and(|next| next != '/') && after[from][at + 1])
                }
                '?' => next.is_some_and(|next| next != '/') && after[from + 1][at + 1],
                '[' => match set(&pattern[from..]) {
                    Some((length, holds)) => {
                        next.is_some_and(|next| next != '/' && holds(next))
                            && after[from + length][at + 1]
                    }
                    None => next == Some('[') && after[from + 1][at + 1],
                },
                '\\' if from + 1 < pattern.len() => {
                    next == Some(pattern[from + 1]) && after[from + 2][at + 1]
                }
                plain => next == Some(plain) && after[from + 1][at + 1],
            };
            after[from][at] = matched;
        }
    }
    after[0][0]
}

/// The set of characters `pattern` begins with, as its length and whether it
/// holds one; none where its bracket is never closed.
fn set(pattern: &[char]) -> Option<(usize, impl Fn(char) -> bool)> {
    let negated = matches!(pattern.get(1), Some('!' | '^'));
    let first = if negated { 2 } else { 1 };
    let mut ranges = Vec::new();
    let mut at = first;
    loop {
        let mut low = *pattern.get(at)?;
        if low == ']' && at > first {
            break;
        }
        if low == '\\' {
            at += 1;
            low = *pattern.get(at)?;
        }
        at += 1;
        let high = match (pattern.get(at), pattern.get(at + 1)) {
            (Some('-'), Some(high)) if *high != ']' => {
                at += 2;
                *high
            }
            _ => low,
        };
        ranges.push((low, high));
    }
    Some((at + 1, move |one: char| {
        ranges
            .iter()
            .any(|(low, high)| (*low..=*high).contains(&one))
            != negated
    }))
}

#[cfg(test)]
mod tests {
    use super::is_for;

    #[test]
    fn a_pattern_is_for_the_branches_github_protects_by_it() {
        for (pattern, name, is) in [
            ("main", "main", true),
            ("main", "mainly", false),
            ("release/*", "release/9", true),
            ("release/*", "release/9/hotfix", false),
            ("release/*", "release/", true),
            ("*", "fix", true),
            ("*", "fix/one", false),
            ("**/*", "fix/one/two", true),
            ("**/*", "fix", true),
            ("release/**/*", "release/9", true),
            ("release/**/*", "release/9/hotfix", true),
            ("*release*", "my-release-9", true),
            ("v?.x", "v1.x", true),
            ("v?.x", "v10.x", false),
            ("v[0-9].x", "v1.x", true),
            ("v[0-9].x", "va.x", false),
            ("v[!0-9].x", "va.x", true),
            ("v[0-9", "v[0-9", true),
            ("odd\\*", "odd*", true),
            ("odd\\*", "oddly", false),
            ("fix", "Fix", false),
            ("", "fix", false),
        ] {
            assert_eq!(is_for(pattern, name), is, "{pattern} {name}");
        }
    }

    /// However many ways there are to read it.
    #[test]
    fn no_pattern_takes_long_to_read() {
        let pattern = "*a".repeat(100) + "b";
        assert!(!is_for(&pattern, &"a".repeat(250)));
    }
}
