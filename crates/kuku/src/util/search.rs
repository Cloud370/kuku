//! Shared matching for interactive lists and server-side completions.

/// Stronger matches sort first. Ties keep the list's own order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rank {
    /// The entire name matches.
    Exact,
    /// The name starts with the query.
    Prefix,
    /// The query occurs verbatim.
    Substring,
    /// Initial letter followed by the remaining letters in order.
    Abbreviation,
    /// Ordered letters elsewhere, or several search terms.
    Partial,
}

/// A case-insensitive, literal picker query. No pattern syntax or typo correction.
pub struct Query {
    text: String,
    // Long pasted phrases still support exact, prefix and substring matching.
    terms: Option<Vec<String>>,
}

const MAX_FUZZY_TERMS: usize = 16;

impl Query {
    /// Normalize the input once per search.
    pub fn new(input: &str) -> Self {
        let text = input.trim().to_lowercase();
        let mut terms = Vec::new();
        for word in text.split_whitespace() {
            if !terms.iter().any(|term| term == word) {
                if terms.len() == MAX_FUZZY_TERMS {
                    return Self { text, terms: None };
                }
                terms.push(word.to_owned());
            }
        }
        Self {
            text,
            terms: Some(terms),
        }
    }

    /// Empty searches preserve the original list.
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Match one searchable name.
    pub fn rank(&self, name: &str) -> Option<Rank> {
        if self.is_empty() {
            return Some(Rank::Exact);
        }
        self.rank_lowercase(&name.to_lowercase())
    }

    /// Match a pre-normalized search field.
    pub fn rank_lowercase(&self, name: &str) -> Option<Rank> {
        let query = self.text.as_str();
        if query.is_empty() || name == query {
            Some(Rank::Exact)
        } else if name.starts_with(query) {
            Some(Rank::Prefix)
        } else if name.contains(query) {
            Some(Rank::Substring)
        } else if self.terms.as_ref()?.iter().all(|part| {
            let mut available = name.chars();
            part.chars().all(|ch| available.any(|letter| letter == ch))
        }) {
            if name.chars().next() == query.chars().next() && !query.contains(char::is_whitespace) {
                Some(Rank::Abbreviation)
            } else {
                Some(Rank::Partial)
            }
        } else {
            None
        }
    }

    /// Order a bounded catalog by its best matching field. Browsing an unfiltered
    /// list borrows it directly, without allocating or sorting on every frame.
    pub fn ranked<'a, T, F: Fn(&Self, &T) -> Option<Rank>>(
        &self,
        items: &'a [T],
        rank: F,
    ) -> impl Iterator<Item = &'a T> + use<'a, T, F> {
        let mut rest = items.iter();
        let mut matches = Vec::new();
        if !self.is_empty() {
            matches.extend(
                rest.by_ref()
                    .filter_map(|item| Some((rank(self, item)?, item))),
            );
            matches.sort_by_key(|(rank, _)| *rank);
        }
        rest.chain(matches.into_iter().map(|(_, item)| item))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_queries_bound_fuzzy_search_without_losing_literal_text() {
        let query = Query::new(&"z ".repeat(8192));
        assert_eq!(query.terms.as_ref().unwrap().len(), 1);
        assert!(query.rank(&format!("{}z", "x".repeat(65535))).is_some());
        let long = (0..=MAX_FUZZY_TERMS)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        let query = Query::new(&long);
        assert!(query.terms.is_none());
        assert_eq!(query.rank(&long), Some(Rank::Exact));
        assert_eq!(
            query.rank(&format!("before {long} after")),
            Some(Rank::Substring)
        );
        assert!(query.rank(&long.replace(' ', "-")).is_none());
    }

    #[test]
    fn ordered_letters_follow_exact_prefix_and_contiguous_results() {
        let names = [
            "ultrafast",
            "xuf",
            "UF-2",
            "uf",
            "Unfiltered",
            "fast",
            "deferred",
        ];
        let query = Query::new(" UF ");
        assert_eq!(
            query
                .ranked(&names, |query, name| query.rank(name))
                .copied()
                .collect::<Vec<_>>(),
            ["uf", "UF-2", "xuf", "ultrafast", "Unfiltered"]
        );
        assert_eq!(Query::new("安装").rank("安装测试"), Some(Rank::Prefix));
        assert!(Query::new("审档").rank("审查文档").is_some());
        assert!(Query::new("档审").rank("审查文档").is_none());
        assert!(Query::new("log agt").rank("Agent build log").is_some());
        assert_eq!(
            Query::new("").ranked(&names, |_, _| unreachable!()).count(),
            names.len()
        );
    }
}
