pub mod autocomplete;
pub mod chord_popup;
pub mod confirm_dialog;
pub mod conversation;
pub mod detail_body;
pub mod error_popup;
pub mod filter_bar;
pub mod help;
pub mod input;
pub mod label_editor;
pub mod picker;
pub mod related;
pub mod status_bar;
pub mod tab_bar;

use ratatui::layout::{Constraint, Layout, Rect};

pub fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let [_, row, _] = Layout::vertical([
        Constraint::Percentage((100 - percent_y) / 2),
        Constraint::Percentage(percent_y),
        Constraint::Percentage((100 - percent_y) / 2),
    ])
    .areas(r);
    let [_, popup, _] = Layout::horizontal([
        Constraint::Percentage((100 - percent_x) / 2),
        Constraint::Percentage(percent_x),
        Constraint::Percentage((100 - percent_x) / 2),
    ])
    .areas(row);
    popup
}

pub fn centered_rect_abs(width: u16, height: u16, r: Rect) -> Rect {
    let x = r.x + r.width.saturating_sub(width) / 2;
    let y = r.y + r.height.saturating_sub(height) / 2;
    Rect::new(x, y, width.min(r.width), height.min(r.height))
}

/// Indices of the items matching `query`, best first; every index, in order,
/// for an empty query.
pub fn fuzzy_rank<'a>(items: impl Iterator<Item = &'a str>, query: &str) -> Vec<usize> {
    use fuzzy_matcher::FuzzyMatcher;
    let matcher = fuzzy_matcher::skim::SkimMatcherV2::default();
    let mut scored: Vec<(usize, i64)> = items
        .enumerate()
        .filter_map(|(i, item)| {
            if query.is_empty() {
                Some((i, 0))
            } else {
                matcher.fuzzy_match(item, query).map(|score| (i, score))
            }
        })
        .collect();
    scored.sort_by_key(|&(_, score)| std::cmp::Reverse(score));
    scored.into_iter().map(|(i, _)| i).collect()
}

struct Component {
    negated: bool,
    annotation: bool,
    flex: bool,
    needle: String,
}

/// On whitespace, except a space after a backslash, which stays in the word,
/// as orderless's `orderless-escapable-split-on-space` does.
fn split_words(query: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut chars = query.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek() == Some(&' ') {
            word.push(' ');
            chars.next();
        } else if c.is_whitespace() {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
        } else {
            word.push(c);
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// Emacs orderless's prefixes: `!` negates, `&` matches the subtitle, `~`
/// matches as a subsequence.
fn components(query: &str) -> impl Iterator<Item = Component> {
    split_words(query).into_iter().map(|word| {
        let (negated, word) = word
            .strip_prefix('!')
            .map_or((false, word.as_str()), |w| (true, w));
        let (annotation, flex, needle) = if let Some(w) = word.strip_prefix('&') {
            (true, false, w)
        } else if let Some(w) = word.strip_prefix('~') {
            (false, true, w)
        } else {
            (false, false, word)
        };
        Component {
            negated,
            annotation,
            flex,
            needle: needle.to_string(),
        }
    })
}

/// Char positions in `haystack` where `needle` first matches, case-folded
/// unless `needle` holds an uppercase letter.
fn find(haystack: &str, needle: &str, flex: bool) -> Option<Vec<usize>> {
    let exact = needle.chars().any(char::is_uppercase);
    let hay: Vec<char> = haystack
        .chars()
        .map(|c| {
            if exact {
                c
            } else {
                c.to_lowercase().next().unwrap_or(c)
            }
        })
        .collect();
    let needle: Vec<char> = needle.chars().collect();
    if flex {
        let mut at = 0;
        let mut hits = Vec::with_capacity(needle.len());
        for n in needle {
            let i = at + hay[at..].iter().position(|&h| h == n)?;
            hits.push(i);
            at = i + 1;
        }
        Some(hits)
    } else {
        let start = (0..=hay.len().checked_sub(needle.len())?)
            .find(|&i| hay[i..i + needle.len()] == needle[..])?;
        Some((start..start + needle.len()).collect())
    }
}

/// Indices of the items matching every space-separated component of `query`,
/// in any order, kept in item order, as Emacs orderless does.
pub fn orderless_filter(items: &[String], subtitles: &[String], query: &str) -> Vec<usize> {
    (0..items.len())
        .filter(|&i| {
            let subtitle = subtitles.get(i).map_or("", String::as_str);
            orderless_matches(&items[i], subtitle, query)
        })
        .collect()
}

/// Whether `item`, annotated by `subtitle`, matches every component of `query`.
pub fn orderless_matches(item: &str, subtitle: &str, query: &str) -> bool {
    components(query).all(|c| {
        // A bare `!` is a component still being typed: it hides nothing.
        if c.negated && c.needle.is_empty() {
            return true;
        }
        let haystack = if c.annotation { subtitle } else { item };
        find(haystack, &c.needle, c.flex).is_some() != c.negated
    })
}

/// Per char of `text`, the index of the component of `query` that matched
/// it; `annotation` marks for the `&` components instead of the plain ones.
pub fn orderless_marks(query: &str, text: &str, annotation: bool) -> Vec<Option<usize>> {
    let mut marks = vec![None; text.chars().count()];
    for (i, c) in components(query).enumerate() {
        if c.negated || c.annotation != annotation || c.needle.is_empty() {
            continue;
        }
        for at in find(text, &c.needle, c.flex).unwrap_or_default() {
            marks[at].get_or_insert(i);
        }
    }
    marks
}

#[cfg(test)]
mod tests {
    use super::{orderless_filter, orderless_marks};

    #[test]
    fn orderless_components_match_in_any_order() {
        let items: Vec<String> = [
            "team/infra#1  Fix parser crash",
            "team/infra#2  Parser rewrite",
            "team/web#3  fix login",
        ]
        .map(String::from)
        .to_vec();
        let subs: Vec<String> = ["opened  @ann", "closed  @bob", "opened  @bob"]
            .map(String::from)
            .to_vec();
        let f = |q| orderless_filter(&items, &subs, q);
        assert_eq!(f(""), vec![0, 1, 2]);
        assert_eq!(f("crash parser"), vec![0]);
        assert_eq!(f("parser !crash"), vec![1]);
        assert_eq!(f("Parser"), vec![1], "uppercase is case-sensitive");
        assert_eq!(f("&@bob"), vec![1, 2]);
        assert_eq!(f("fix &opened !"), vec![0, 2]);
        assert_eq!(f("~tmweb"), vec![2]);
        assert_eq!(
            f("parser\\ crash"),
            vec![0],
            "an escaped space stays in the word"
        );
        assert_eq!(f("crash\\ parser"), Vec::<usize>::new());

        let marks = orderless_marks("rs !x &y ~fa", "Parser fail", false);
        let hit: String = marks
            .iter()
            .map(|m| {
                m.map_or('.', |i| {
                    char::from_digit(u32::try_from(i).unwrap(), 10).unwrap()
                })
            })
            .collect();
        assert_eq!(
            hit, "..00...33..",
            "negated and `&` components mark nothing here"
        );
    }
}
