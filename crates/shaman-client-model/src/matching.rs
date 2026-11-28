//! How what a reader types is matched against what a list holds.
//!
//! There are two ways, and each list says which it narrows by: the catalog's
//! completions and the Skills offered rank their candidates by
//! [`fuzzy_score`], so a slash command's completions and a palette rank
//! alike, and a picker keeps the rows [`fuzzy_matches`] carries, in the order
//! it holds them.

/// How well `candidate` matches `query`, lower being better, or none where it
/// does not match at all. In whatever case either is written: the candidate
/// itself scores best, then one it begins, one it holds whole, nearest the
/// start first, and last one holding the query's characters in order apart,
/// the fewer between them the better. An empty query matches everything
/// equally.
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<usize> {
    if query.is_empty() {
        return Some(0);
    }
    let query = query.to_lowercase();
    let candidate = candidate.to_lowercase();
    if candidate == query {
        return Some(0);
    }
    if candidate.starts_with(&query) {
        return Some(100 + candidate.len().saturating_sub(query.len()));
    }
    if let Some(index) = candidate.find(&query) {
        return Some(200 + index);
    }

    let mut positions = candidate.char_indices();
    let mut previous = None;
    let mut gaps = 0;
    for query_character in query.chars() {
        let (position, _) =
            positions.find(|(_, candidate_character)| *candidate_character == query_character)?;
        if let Some(previous) = previous {
            gaps += position.saturating_sub(previous + 1);
        }
        previous = Some(position);
    }
    Some(300 + gaps)
}
/// Whether `candidate` carries `query`: its characters in order, but not
/// necessarily together, and in whatever case the reader reached for. An empty
/// query is carried by everything, so a reader who has typed nothing is shown
/// the whole list.
pub fn fuzzy_matches(query: &str, candidate: &str) -> bool {
    let mut candidate = candidate.chars().flat_map(char::to_lowercase);
    query
        .chars()
        .flat_map(char::to_lowercase)
        .all(|character| candidate.by_ref().any(|candidate| candidate == character))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_score_ranks_the_candidate_itself_then_its_start_then_within_then_apart() {
        assert_eq!(fuzzy_score("", "anything"), Some(0));
        assert_eq!(fuzzy_score("model", "Model"), Some(0));
        assert_eq!(fuzzy_score("mod", "models"), Some(103));
        assert_eq!(fuzzy_score("del", "models"), Some(202));
        assert_eq!(fuzzy_score("mdl", "models"), Some(302));
        assert_eq!(fuzzy_score("ml", "models"), Some(303));
        assert_eq!(fuzzy_score("zz", "models"), None);
        assert_eq!(fuzzy_score("sledom", "models"), None, "out of order");
    }

    #[test]
    fn a_picker_keeps_a_row_carrying_the_query_in_order_in_any_case() {
        assert!(fuzzy_matches("", "anything"));
        assert!(fuzzy_matches("gpt", "GPT-5 Codex"));
        assert!(fuzzy_matches("g5c", "GPT-5 Codex"));
        assert!(!fuzzy_matches("c5g", "GPT-5 Codex"));
        assert!(!fuzzy_matches("gptz", "GPT-5 Codex"));
    }
}
