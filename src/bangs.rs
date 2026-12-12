//! Bangs: `!yt cats` searches YouTube for "cats", wherever the bang sits in
//! the query. The format and the built-in triggers come from Kagi's open list.
//! `[[bangs]]` in the config adds more and wins over the built-in ones.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::sync::{Arc, OnceLock};

use serde::Deserialize;

const BUILT_IN: &[u8] = include_bytes!("bangs.deflate");

/// Marks a built-in site search on the user's `search_url`; see
/// `scripts/update-bangs.py`.
const WEB: &str = "web:";

/// One bang, with Kagi's field names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Bang {
    /// Website name.
    pub s: String,
    /// Domain.
    pub d: String,
    /// Trigger, typed after `!`.
    pub t: String,
    /// More triggers for the same bang.
    pub ts: Vec<String>,
    /// URL template. `{{{s}}}` is replaced by the search.
    pub u: String,
    /// Domain opened by a bang without a search, with `open_snap_domain`.
    pub ad: Option<String>,
    /// Format flags. Without them, all four are on.
    pub fmt: Option<Vec<String>>,
}

struct BuiltIn {
    bangs: Vec<Bang>,
    by_trigger: HashMap<Arc<str>, usize>,
    by_prefix: Vec<BuiltInTrigger>,
}

struct BuiltInTrigger {
    lower: Arc<str>,
    bang: usize,
    alias: usize,
    len: usize,
    preferred: Option<usize>,
}

impl BuiltIn {
    fn load() -> Self {
        let data = miniz_oxide::inflate::decompress_to_vec(BUILT_IN).expect("valid compressed bangs");
        let data = std::str::from_utf8(&data).expect("UTF-8 bangs");
        Self::parse(data)
    }

    fn parse(data: &str) -> Self {
        let (counts, data) = data.split_once('\n').expect("built-in bang counts");
        let (bangs, triggers) = counts.split_once('\t').expect("valid bang counts");
        let bangs = bangs.parse().expect("valid bang count");
        let triggers = triggers.parse().expect("valid trigger count");
        let mut list = Self {
            bangs: Vec::with_capacity(bangs),
            by_trigger: HashMap::with_capacity(triggers),
            by_prefix: Vec::with_capacity(triggers),
        };
        for line in data.lines() {
            let mut fields = line.splitn(8, '\t');
            let [t, s, d, u, ad, ts, fmt, rank] =
                std::array::from_fn(|_| fields.next().expect("valid built-in bang row"));
            let bang = Bang {
                t: t.into(),
                s: s.into(),
                d: d.into(),
                u: u.into(),
                ad: (!ad.is_empty()).then(|| ad.into()),
                ts: parse_list(ts),
                fmt: (fmt != "-").then(|| parse_list(fmt)),
            };
            let preferred = (!rank.is_empty()).then(|| rank.parse().expect("valid bang rank"));
            let index = list.bangs.len();
            for (alias, trigger) in bang.triggers().enumerate() {
                let lower: Arc<str> = if trigger.is_ascii() && !trigger.bytes().any(|b| b.is_ascii_uppercase()) {
                    trigger.into()
                } else {
                    trigger.to_lowercase().into()
                };
                // The first owner in Kagi's order wins, including aliases.
                if let std::collections::hash_map::Entry::Vacant(entry) = list.by_trigger.entry(lower) {
                    list.by_prefix.push(BuiltInTrigger {
                        lower: Arc::clone(entry.key()),
                        bang: index,
                        alias,
                        len: trigger.chars().count(),
                        preferred,
                    });
                    entry.insert(index);
                }
            }
            list.bangs.push(bang);
        }
        list.by_prefix.sort_unstable_by(|a, b| a.lower.cmp(&b.lower));
        list
    }

    fn with_prefix(&self, prefix: &str) -> &[BuiltInTrigger] {
        let start = self.by_prefix.partition_point(|entry| entry.lower.as_ref() < prefix);
        let end = self.by_prefix[start..].partition_point(|entry| entry.lower.starts_with(prefix));
        &self.by_prefix[start..start + end]
    }
}

fn parse_list(field: &str) -> Vec<String> {
    field.split_terminator('\x1f').map(String::from).collect()
}

/// The built-in bangs and indexes, loaded on first use.
fn built_in() -> &'static BuiltIn {
    static LIST: OnceLock<BuiltIn> = OnceLock::new();
    LIST.get_or_init(BuiltIn::load)
}

impl Bang {
    pub fn triggers(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.t.as_str()).chain(self.ts.iter().map(String::as_str))
    }

    fn has_trigger(&self, trigger: &str) -> bool {
        self.triggers().any(|t| t.to_lowercase() == trigger)
    }

    fn flag(&self, name: &str) -> bool {
        self.fmt.as_ref().is_none_or(|flags| flags.iter().any(|f| f == name))
    }

    /// The website's name, or its trigger when it has none.
    pub fn name(&self) -> &str {
        if self.s.trim().is_empty() { &self.t } else { &self.s }
    }

    /// Whether the bang searches its site on the user's `search_url`.
    pub fn searches_the_web(&self) -> bool {
        self.u.starts_with(WEB)
    }

    /// The page to open for `query`. Without a search, the site itself.
    /// Site searches, such as `!4chan`, search with `search_url`.
    pub fn url(&self, query: &str, search_url: &str) -> String {
        if query.is_empty()
            && self.flag("open_snap_domain")
            && let Some(domain) = self.ad.as_deref().filter(|d| is_host(d))
        {
            return format!("https://{domain}");
        }
        if let Some(template) = self.u.strip_prefix(WEB) {
            let text = template.replace("{{{s}}}", query);
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            return search_url.replace("{query}", &encode(&text, true));
        }
        if query.is_empty() {
            if self.flag("open_base_path")
                && let Some(base) = base(&self.u)
            {
                return base;
            }
            return self.u.replace("{{{s}}}", "");
        }
        let query = if self.flag("url_encode_placeholder") {
            encode(query, self.flag("url_encode_space_to_plus"))
        } else {
            query.to_owned()
        };
        self.u.replace("{{{s}}}", &query)
    }

    /// Why this config entry can't be used, if it can't.
    fn problem(&self) -> Option<&'static str> {
        if self.t.trim().is_empty() {
            Some("needs a trigger, t")
        } else if self.triggers().any(|t| t.is_empty() || t.contains(char::is_whitespace)) {
            Some("has a trigger with a space")
        } else if !self.searches_the_web() && base(&self.u).is_none() {
            Some("needs a URL, u, that starts with https:// and a host")
        } else if self.ad.as_deref().is_some_and(|ad| !is_host(ad)) {
            Some("needs a domain, ad, such as example.com")
        } else {
            None
        }
    }
}

/// `scheme://host/` of an http(s) URL template with a host.
fn base(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let host = rest.split(['/', '?', '#']).next().filter(|h| is_host(h))?;
    Some(format!("{scheme}://{host}/"))
}

/// A host name, with an optional port: no spaces, no placeholder, and at least
/// one character that isn't a dot or a colon.
fn is_host(host: &str) -> bool {
    !host.contains("{{{")
        && !host.contains(['/', '?', '#', '@', '\\'])
        && !host.contains(char::is_whitespace)
        && host.chars().any(|c| c != '.' && c != ':')
}

/// Percent-encodes `s` for a URL, with spaces as `+` or `%20`.
pub fn encode(s: &str, space_to_plus: bool) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' if space_to_plus => out.push('+'),
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

/// Drops config entries that can't be used, and says which and why.
pub fn drop_unusable(custom: &mut Vec<Bang>) -> Option<String> {
    let mut problems = Vec::new();
    custom.retain(|bang| match bang.problem() {
        Some(problem) => {
            let name = if bang.t.trim().is_empty() { bang.name() } else { &bang.t };
            problems.push(format!("config.toml: the bang \"{name}\" {problem}. Skipping it."));
            false
        }
        None => true,
    });
    (!problems.is_empty()).then(|| problems.join("\n"))
}

/// The bang for a lowercase trigger: the config's first, then the built-in ones.
fn lookup<'a>(trigger: &str, custom: &'a [Bang]) -> Option<&'a Bang> {
    custom.iter().find(|bang| bang.has_trigger(trigger)).or_else(|| {
        let list = built_in();
        list.by_trigger.get(trigger).map(|&index| &list.bangs[index])
    })
}

/// A bang found in a query.
#[derive(Debug, PartialEq)]
pub struct Found<'a> {
    pub bang: &'a Bang,
    /// The trigger as typed, without `!`.
    pub trigger: String,
    /// The query without the bang.
    pub query: String,
}

/// The first word that is `!` and a known trigger, anywhere in the query: at
/// the start or after whitespace. The query keeps its other text as typed,
/// without the bang and the space after it.
pub fn find<'a>(query: &str, custom: &'a [Bang]) -> Option<Found<'a>> {
    let mut from = 0;
    while let Some(offset) = query[from..].find('!') {
        let start = from + offset;
        let after = start + 1;
        let end = query[after..]
            .find(char::is_whitespace)
            .map_or(query.len(), |i| after + i);
        let at_word_start = query[..start].chars().next_back().is_none_or(char::is_whitespace);
        if at_word_start && end > after {
            let trigger = query[after..end].to_lowercase();
            let Some(bang) = lookup(&trigger, custom) else {
                from = end;
                continue;
            };
            let before = query[..start].trim();
            let rest = query[end..].trim();
            let text = match (before.is_empty(), rest.is_empty()) {
                (true, _) => rest.to_owned(),
                (_, true) => before.to_owned(),
                _ => format!("{before} {rest}"),
            };
            return Some(Found {
                bang,
                trigger,
                query: text,
            });
        }
        from = end.max(after);
    }
    None
}

/// Bangs with a trigger that starts with `prefix`, one trigger per site.
/// Prefer exact matches, custom bangs, and the original built-in selection.
/// For one-letter prefixes, put popular suggestions ahead of obscure exact
/// matches. A built-in site can still suggest aliases the config did not take.
pub fn suggest<'a>(prefix: &str, custom: &'a [Bang], limit: usize) -> Vec<(&'a str, &'a Bang)> {
    if limit == 0 {
        return Vec::new();
    }
    let prefix = prefix.to_lowercase();
    let one_letter = prefix.chars().count() == 1;
    let rank = |exact: bool, preferred: bool, len, site_order, alias_order| SuggestionRank {
        inexact_long_prefix: !one_letter && !exact,
        outside_preferred: !preferred,
        inexact: !exact,
        len,
        site_order,
        alias_order,
    };
    let mut best = Vec::new();
    let mut custom_triggers = HashSet::new();
    for (site, bang) in custom.iter().enumerate() {
        for (alias, trigger) in bang.triggers().enumerate() {
            let lower = trigger.to_lowercase();
            if lower.starts_with(&prefix) {
                let rank = rank(lower == prefix, true, trigger.chars().count(), site, alias);
                if custom_triggers.insert(lower) {
                    offer(&mut best, Suggestion { rank, trigger, bang }, limit);
                }
            }
        }
    }
    let list = built_in();
    for entry in list.with_prefix(&prefix) {
        let lower = entry.lower.as_ref();
        if custom_triggers.contains(lower) {
            continue;
        }
        let bang = &list.bangs[entry.bang];
        let trigger = if entry.alias == 0 {
            &bang.t
        } else {
            &bang.ts[entry.alias - 1]
        };
        let rank = rank(
            lower == prefix,
            entry.preferred.is_some(),
            entry.len,
            entry.preferred.map_or(entry.bang, |rank| custom.len() + rank),
            entry.alias,
        );
        offer(&mut best, Suggestion { rank, trigger, bang }, limit);
    }
    best.into_iter().map(|item| (item.trigger, item.bang)).collect()
}

struct Suggestion<'a> {
    rank: SuggestionRank,
    trigger: &'a str,
    bang: &'a Bang,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct SuggestionRank {
    inexact_long_prefix: bool,
    outside_preferred: bool,
    inexact: bool,
    len: usize,
    site_order: usize,
    alias_order: usize,
}

// Keep only the best few suggestions. A better alias can replace its site's
// previous entry, and entries outside the limit do not need to be sorted.
fn offer<'a>(best: &mut Vec<Suggestion<'a>>, item: Suggestion<'a>, limit: usize) {
    if best.len() == limit && best.last().is_some_and(|last| item.rank >= last.rank) {
        return;
    }
    if let Some(index) = best.iter().position(|other| std::ptr::eq(other.bang, item.bang)) {
        if best[index].rank <= item.rank {
            return;
        }
        best.remove(index);
    }
    if best.len() == limit {
        best.pop();
    }
    let index = best.partition_point(|other| other.rank < item.rank);
    best.insert(index, item);
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEARCH: &str = "https://search.example/?q={query}";

    fn bang(t: &str, u: &str) -> Bang {
        Bang {
            s: format!("Site {t}"),
            d: "example.com".into(),
            t: t.into(),
            u: u.into(),
            ..Bang::default()
        }
    }

    #[test]
    fn the_built_in_list_parses_and_every_trigger_is_indexed() {
        let list = built_in();
        assert_eq!(list.bangs.len(), 10_875);
        let mut seen = HashSet::new();
        for (index, bang) in list.bangs.iter().enumerate() {
            assert_eq!(bang.problem(), None, "{}", bang.t);
            for trigger in bang.triggers() {
                let lower = trigger.to_lowercase();
                if seen.insert(lower.clone()) {
                    assert_eq!(list.by_trigger[lower.as_str()], index);
                }
            }
        }
        assert_eq!(list.by_trigger.len(), seen.len());
        assert_eq!(list.by_prefix.len(), seen.len());
    }

    #[test]
    fn repeated_triggers_go_to_the_first_bang_even_if_they_are_aliases() {
        let list = BuiltIn::parse(concat!(
            "2\t4\n",
            "a\tA\t\thttps://a.example\t\talt\t-\t\n",
            "ALT\tB\t\thttps://b.example\t\talternate\t-\t",
        ));
        assert_eq!(list.by_trigger["alt"], 0);
        assert_eq!(
            list.with_prefix("alt")
                .iter()
                .map(|entry| entry.bang)
                .collect::<Vec<_>>(),
            [0, 1]
        );
    }

    #[test]
    fn finds_a_bang_anywhere_in_the_query() {
        for query in ["!yt cats", "cats !yt", "funny !YT cats"] {
            let found = find(query, &[]).unwrap();
            assert_eq!(found.bang.s, "YouTube", "{query}");
            assert_eq!(found.trigger, "yt");
        }
        assert_eq!(find("funny !yt cats", &[]).unwrap().query, "funny cats");
        // The rest of the query stays as typed, double spaces included.
        assert_eq!(find("  a  b !yt c  d ", &[]).unwrap().query, "a  b c  d");
        assert_eq!(find("!yt\tcats", &[]).unwrap().query, "cats");
        // No `!` at all, or a bang inside a word later on.
        assert_eq!(find("plain words", &[]), None);
        assert_eq!(find("wow! !yt cats", &[]).unwrap().query, "wow! cats");
        // Another trigger of the same bang.
        assert_eq!(find("!youtube cats", &[]).unwrap().bang.s, "YouTube");
        // Not a bang: unknown, a bare `!`, or `!` inside a word.
        assert_eq!(find("!nosuchbang cats", &[]), None);
        assert_eq!(find("cats !", &[]), None);
        assert_eq!(find("hi!yt", &[]), None);
        // The first known bang counts; a later one stays in the search.
        let found = find("!nosuchbang !w rust !gh", &[]).unwrap();
        assert_eq!(
            (found.bang.s.as_str(), found.query.as_str()),
            ("Wikipedia", "!nosuchbang rust !gh")
        );
    }

    #[test]
    fn builds_urls_with_kagis_format_flags() {
        let youtube = find("!yt", &[]).unwrap().bang;
        assert_eq!(
            youtube.url("cats & dogs", SEARCH),
            "https://www.youtube.com/results?search_query=cats+%26+dogs"
        );
        // A bang alone opens the site.
        assert_eq!(youtube.url("", SEARCH), "https://www.youtube.com/");
        // Hacker News opens its snap domain without a search.
        let hn = find("!hn", &[]).unwrap().bang;
        assert_eq!(hn.url("", SEARCH), "https://news.ycombinator.com");
        assert_eq!(hn.url("rust lang", SEARCH), "https://hn.algolia.com/?q=rust+lang");
        // DeepL lists flags without url_encode_space_to_plus, so spaces are %20.
        let deepl = find("!deepl", &[]).unwrap().bang;
        assert_eq!(
            deepl.url("guten tag", SEARCH),
            "https://www.deepl.com/translator#xx/en/guten%20tag"
        );
        let mut raw = bang("raw", "https://example.com/{{{s}}}");
        raw.fmt = Some(Vec::new());
        assert_eq!(raw.url("a b", SEARCH), "https://example.com/a b");
        assert_eq!(raw.url("", SEARCH), "https://example.com/");
    }

    #[test]
    fn opens_relative_fixed_and_kagi_parsed_destinations() {
        let url = |trigger, query| lookup(trigger, &[]).unwrap().url(query, SEARCH);
        assert_eq!(
            url("cpp", "vector"),
            "https://search.example/?q=vector+site%3Acppreference.com"
        );
        assert_eq!(url("cpp", ""), "https://cppreference.com");
        assert_eq!(url("ass", ""), "https://www.amazon.com/gp/subscribe-and-save/manager/");
        // Templates only Kagi can expand are left out.
        assert!(lookup("rsr", &[]).is_none() && lookup("rtfd", &[]).is_none());
    }

    #[test]
    fn config_bangs_win_over_built_in_ones() {
        let custom = [bang("yt", "https://invidious.example/search?q={{{s}}}")];
        let found = find("!yt cats", &custom).unwrap();
        assert_eq!(
            found.bang.url(&found.query, SEARCH),
            "https://invidious.example/search?q=cats"
        );
        // YouTube's other triggers still work.
        assert_eq!(find("!youtube cats", &custom).unwrap().bang.s, "YouTube");
        // The override is per trigger: `yt` suggests the config's bang, and
        // YouTube is still suggested by the triggers it kept, such as `ytb`.
        let suggested = suggest("yt", &custom, 8);
        assert_eq!(suggested[0], ("yt", &custom[0]));
        assert!(
            suggested.iter().any(|&(t, b)| b.s == "YouTube" && t == "ytb"),
            "{suggested:?}"
        );
        let suggested = suggest("y", &custom, 8);
        assert!(suggested.contains(&("yt", &custom[0])), "{suggested:?}");
        let youtube = suggested.iter().find(|(_, b)| b.s == "YouTube").expect("YouTube");
        assert_eq!(youtube.0, "you");
    }

    #[test]
    fn suggests_bangs_while_one_is_typed() {
        let suggested = suggest("gh", &[], 8);
        assert_eq!(suggested[0].0, "gh");
        assert_eq!(suggested[0].1.s, "GitHub");
        assert!(suggest("g", &[], 3).len() <= 3);
        assert_eq!(suggest("g", &[], 8)[0].1.s, "Google");
        assert_eq!(suggest("y", &[], 3)[0].1.s, "YouTube");
        assert_eq!(find("!y", &[]).unwrap().bang.s, "Yahoo!");
        assert!(suggest("zzzz", &[], 8).is_empty());
    }

    #[test]
    fn unusable_config_bangs_are_skipped_with_a_warning() {
        let mut custom = vec![
            bang("ok", "https://example.com/?q={{{s}}}"),
            bang("", "https://example.com/?q={{{s}}}"),
            bang("two words", "https://example.com/?q={{{s}}}"),
            bang("nourl", ""),
            bang("ftp", "ftp://example.com/{{{s}}}"),
            bang("nohost", "https://"),
            bang("slash", "https:///search?q={{{s}}}"),
            bang("placeholder", "https://{{{s}}}"),
            bang("dots", "https://./?q={{{s}}}"),
            Bang {
                ad: Some("https://bad.example".into()),
                ..bang("badsnap", "https://example.com/?q={{{s}}}")
            },
            Bang {
                ad: Some("snap.example.com".into()),
                ..bang("snap", "HTTPS://example.com:8080/?q={{{s}}}")
            },
        ];
        let warning = drop_unusable(&mut custom).unwrap();
        let kept: Vec<&str> = custom.iter().map(|b| b.t.as_str()).collect();
        assert_eq!(kept, ["ok", "snap"]);
        assert_eq!(warning.lines().count(), 9, "{warning}");
        assert!(warning.contains("\"nourl\" needs a URL"), "{warning}");
        assert!(warning.contains("\"nohost\" needs a URL"), "{warning}");
        assert!(warning.contains("\"badsnap\" needs a domain"), "{warning}");
        assert_eq!(drop_unusable(&mut custom), None);
        // A broken URL never shadows a built-in trigger.
        let mut custom = vec![bang("yt", "https://")];
        drop_unusable(&mut custom);
        assert_eq!(find("!yt cats", &custom).unwrap().bang.s, "YouTube");
    }

    #[test]
    fn encodes_spaces_either_way() {
        assert_eq!(encode("a b&c", true), "a+b%26c");
        assert_eq!(encode("a b", false), "a%20b");
        assert_eq!(encode("ü", true), "%C3%BC");
    }
}
