//! Keyword matching, editor limits and waiting for the first result batch.

use std::time::{Duration, Instant};

use wisp_plugin_api::MAX_QUERY;

use crate::{editor::Editor, plugins::LauncherPlugin};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Query<'a> {
    Bare,
    Scoped(&'a str),
}

impl<'a> Query<'a> {
    pub(super) fn text(self) -> &'a str {
        match self {
            Self::Bare => "",
            Self::Scoped(text) => text,
        }
    }
}

pub(super) fn find<'a, 'b>(query: &'a str, providers: &'b [LauncherPlugin]) -> Option<(&'b LauncherPlugin, Query<'a>)> {
    providers
        .iter()
        .filter_map(|provider| {
            let keyword = provider.keyword.as_deref()?;
            Some((provider, parse(query, keyword)?))
        })
        .min_by(|(a, _), (b, _)| a.id.as_str().cmp(b.id.as_str()))
}

fn parse<'a>(query: &'a str, keyword: &str) -> Option<Query<'a>> {
    if let Some((head, tail)) = query.split_at_checked(keyword.len())
        && head.eq_ignore_ascii_case(keyword)
        && let Some(text) = tail.strip_prefix(' ')
    {
        return Some(Query::Scoped(text));
    }
    query.trim().eq_ignore_ascii_case(keyword).then_some(Query::Bare)
}

/// Plugins whose keyword or name starts with what was typed, offered as rows
/// so their keyword can be found without knowing it.
pub(super) fn suggestions<'a>(
    query: &str,
    providers: &'a [LauncherPlugin],
) -> impl Iterator<Item = &'a LauncherPlugin> {
    let query = query.trim().to_lowercase();
    providers.iter().filter(move |provider| {
        let Some(keyword) = provider.keyword.as_deref() else {
            return false;
        };
        let name = provider.name.to_lowercase();
        query.chars().count() >= 2
            && (keyword.to_lowercase().starts_with(&query)
                || name.starts_with(&query)
                || name.split_whitespace().any(|word| word.starts_with(&query)))
    })
}

/// Keep an existing suffix intact when typing or pasting into it.
pub(super) fn insert(editor: &mut Editor, text: &str, providers: &[LauncherPlugin]) -> bool {
    let selection = editor.selection();
    if let Some((_, Query::Scoped(suffix))) = find(editor.text(), providers)
        && selection.start >= editor.text().len() - suffix.len()
    {
        let room = MAX_QUERY.saturating_sub(suffix.len() - selection.len());
        let mut filtered = String::new();
        for ch in text.chars().filter(|ch| !ch.is_control()) {
            if filtered.len() + ch.len_utf8() > room {
                break;
            }
            filtered.push(ch);
        }
        if filtered.is_empty() && !text.is_empty() {
            return false;
        }
        editor.insert(&filtered);
    } else {
        editor.insert(text);
    }
    normalize(editor, providers);
    true
}

/// A change to the prefix or the provider list can put existing text in keyword mode.
pub(super) fn normalize(editor: &mut Editor, providers: &[LauncherPlugin]) {
    if let Some((_, Query::Scoped(suffix))) = find(editor.text(), providers) {
        editor.limit_suffix(editor.text().len() - suffix.len(), MAX_QUERY);
    }
}

pub(super) const OPEN_WAIT_MS: u32 = 250;
const OPEN_WAIT: Duration = Duration::from_millis(OPEN_WAIT_MS as u64);

#[derive(Default)]
pub(super) struct FirstBatch {
    received: bool,
    open_until: Option<Instant>,
}

impl FirstBatch {
    pub(super) fn waiting(&self) -> bool {
        !self.received
    }

    /// Returns true when the caller needs to start a timer.
    pub(super) fn request_open(&mut self, now: Instant) -> bool {
        if self.received || self.open_until.is_some() {
            return false;
        }
        self.open_until = Some(now + OPEN_WAIT);
        true
    }

    /// Only the first batch can satisfy a pending open.
    pub(super) fn receive(&mut self, has_items: bool, now: Instant) -> bool {
        self.received = true;
        self.open_until
            .take()
            .is_some_and(|deadline| now < deadline && has_items)
    }

    pub(super) fn expire(&mut self, now: Instant) -> bool {
        if self.open_until.is_some_and(|deadline| now < deadline) {
            return false;
        }
        self.open_until = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::Id;

    fn provider(id: &str) -> LauncherPlugin {
        LauncherPlugin {
            id: Id::parse(id).unwrap(),
            name: id.into(),
            keyword: Some("note".into()),
            global: false,
        }
    }

    #[test]
    fn suggests_a_plugin_by_its_keyword_or_name() {
        let mut notes = provider("notes@wisp");
        notes.name = "Quick Notes".into();
        let mut silent = provider("silent@wisp");
        silent.keyword = None;
        let providers = [notes, silent];
        let names = |query| {
            suggestions(query, &providers)
                .map(|p| p.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names("no"), ["Quick Notes"]);
        assert_eq!(names("QUICK"), ["Quick Notes"]);
        assert_eq!(names(" notes "), ["Quick Notes"]);
        assert!(names("n").is_empty());
        assert!(names("tes").is_empty());
        assert!(names("silent").is_empty());
    }

    #[test]
    fn keyword_is_case_insensitive_and_only_the_first_space_is_a_separator() {
        assert_eq!(parse("NOTE", "note"), Some(Query::Bare));
        assert_eq!(parse(" NOTE ", "note"), Some(Query::Bare));
        assert_eq!(parse("note ", "note"), Some(Query::Scoped("")));
        assert_eq!(parse("note note", "note"), Some(Query::Scoped("note")));
        assert_eq!(parse("NoTe  notes ", "note"), Some(Query::Scoped(" notes ")));
        assert_eq!(parse("notepad", "note"), None);
        assert_eq!(parse("notépad", "note"), None);
    }

    #[test]
    fn duplicate_keywords_go_to_first_id_even_if_providers_are_unsorted() {
        let providers = [provider("notes@z"), provider("notes@a")];
        for query in ["note", "note "] {
            assert_eq!(find(query, &providers).unwrap().0.id, providers[1].id);
        }
    }

    #[test]
    fn editor_limits_utf8_and_preserves_text_after_an_insertion() {
        let providers = [provider("notes@wisp")];
        let mut editor = Editor::default();
        insert(
            &mut editor,
            &format!("note {}eé", "x".repeat(MAX_QUERY - 2)),
            &providers,
        );
        assert_eq!(find(editor.text(), &providers).unwrap().1.text().len(), MAX_QUERY - 1);
        editor.left(false, false);
        assert!(!insert(&mut editor, "é", &providers));
        assert!(insert(&mut editor, "	xxx", &providers));
        assert!(editor.text().ends_with("xe"));
        assert_eq!(find(editor.text(), &providers).unwrap().1.text().len(), MAX_QUERY);
        editor.home(false);
        editor.right(true, false);
        assert!(editor.backspace(false));
        normalize(&mut editor, &providers);
        assert!(find(editor.text(), &providers).is_none());
        assert!(insert(&mut editor, " ", &providers));
        assert_eq!(find(editor.text(), &providers).unwrap().1.text().len(), MAX_QUERY);
        editor.set_text(&format!("normal {}", "a".repeat(MAX_QUERY + 1)));
        normalize(&mut editor, &providers);
        assert_eq!(editor.text().len(), MAX_QUERY + 8);
    }

    #[test]
    fn enter_before_results_opens_only_the_first_batch_within_the_deadline() {
        let now = Instant::now();
        let mut batch = FirstBatch::default();
        assert!(batch.request_open(now));
        assert!(!batch.request_open(now + Duration::from_millis(100)));
        assert!(batch.receive(true, now + Duration::from_millis(200)));
        assert!(!batch.waiting());
        assert!(!batch.receive(true, now + Duration::from_millis(210)));
        assert!(!batch.request_open(now + Duration::from_millis(220)));

        let mut empty = FirstBatch::default();
        assert!(empty.request_open(now));
        assert!(!empty.receive(false, now));
        assert!(!empty.receive(true, now));

        let mut late = FirstBatch::default();
        assert!(late.request_open(now));
        assert!(!late.receive(true, now + OPEN_WAIT));

        let mut expired = FirstBatch::default();
        assert!(expired.request_open(now));
        assert!(!expired.expire(now));
        assert!(expired.expire(now + OPEN_WAIT));
        assert!(expired.waiting());
        assert!(!expired.receive(true, now + OPEN_WAIT));
    }
}
