//! Bangs: `!yt cats` searches YouTube for "cats", wherever the bang sits in
//! the query. The format and the built-in triggers come from Kagi's open list
//! (`src/bangs.toml`); `[[bangs]]` in the config adds more and wins over the
//! built-in ones.

use std::fmt::Write;
use std::sync::OnceLock;

use serde::Deserialize;

const BUILT_IN: &str = include_str!("bangs.toml");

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

#[derive(Deserialize)]
struct List {
    bangs: Vec<Bang>,
}

/// The built-in bangs, parsed on first use.
pub fn built_in() -> &'static [Bang] {
    static LIST: OnceLock<Vec<Bang>> = OnceLock::new();
    LIST.get_or_init(|| toml::from_str::<List>(BUILT_IN).expect("valid built-in bangs").bangs)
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

    /// The page to open for `query`. Without a search, the site itself.
    pub fn url(&self, query: &str) -> String {
        if query.is_empty() {
            if self.flag("open_snap_domain")
                && let Some(domain) = self.ad.as_deref().filter(|d| is_host(d))
            {
                return format!("https://{domain}");
            }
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
        } else if base(&self.u).is_none() {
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

/// The bang for `trigger`: the config's first, then the built-in ones.
fn lookup<'a>(trigger: &str, custom: &'a [Bang]) -> Option<&'a Bang> {
    let trigger = trigger.to_lowercase();
    custom.iter().chain(built_in()).find(|bang| bang.has_trigger(&trigger))
}

/// Whether `trigger` (lowercase) leads to `bang`, and not to a config bang
/// that took it over.
fn owns(bang: &Bang, trigger: &str, custom: &[Bang]) -> bool {
    lookup(trigger, custom).is_some_and(|owner| std::ptr::eq(owner, bang))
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
        if at_word_start
            && end > after
            && let Some(bang) = lookup(&query[after..end], custom)
        {
            let before = query[..start].trim();
            let rest = query[end..].trim();
            let text = match (before.is_empty(), rest.is_empty()) {
                (true, _) => rest.to_owned(),
                (_, true) => before.to_owned(),
                _ => format!("{before} {rest}"),
            };
            return Some(Found {
                bang,
                trigger: query[after..end].to_lowercase(),
                query: text,
            });
        }
        from = end.max(after);
    }
    None
}

/// Bangs with a trigger that starts with `prefix`, for a query that is only a
/// bang being typed. Each site comes with its best trigger that still leads to
/// it: exact matches first, then shorter triggers. A trigger the config took
/// over counts for the config's bang, and the built-in site keeps its others.
pub fn suggest<'a>(prefix: &str, custom: &'a [Bang], limit: usize) -> Vec<(&'a str, &'a Bang)> {
    let prefix = prefix.to_lowercase();
    let mut found: Vec<(&str, &Bang)> = Vec::new();
    for bang in custom.iter().chain(built_in()) {
        let best = bang
            .triggers()
            .filter(|t| {
                let t = t.to_lowercase();
                t.starts_with(&prefix) && owns(bang, &t, custom)
            })
            .min_by_key(|t| (t.to_lowercase() != prefix, t.chars().count()));
        if let Some(trigger) = best {
            found.push((trigger, bang));
        }
    }
    found.sort_by_key(|(t, _)| (t.to_lowercase() != prefix, t.chars().count()));
    found.truncate(limit);
    found
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn the_built_in_list_parses_and_every_trigger_is_unique() {
        let list = built_in();
        assert!(list.len() >= 50, "{}", list.len());
        let mut seen = std::collections::HashSet::new();
        for bang in list {
            assert_eq!(bang.problem(), None, "{}", bang.t);
            assert!(bang.u.contains("{{{s}}}"), "{}", bang.t);
            for trigger in bang.triggers() {
                assert!(seen.insert(trigger.to_lowercase()), "repeated trigger {trigger}");
            }
        }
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
            youtube.url("cats & dogs"),
            "https://www.youtube.com/results?search_query=cats+%26+dogs"
        );
        // A bang alone opens the site.
        assert_eq!(youtube.url(""), "https://www.youtube.com/");
        // Hacker News opens its snap domain without a search.
        let hn = find("!hn", &[]).unwrap().bang;
        assert_eq!(hn.url(""), "https://news.ycombinator.com");
        assert_eq!(hn.url("rust lang"), "https://hn.algolia.com/?q=rust+lang");
        // DeepL lists flags without url_encode_space_to_plus, so spaces are %20.
        let deepl = find("!deepl", &[]).unwrap().bang;
        assert_eq!(
            deepl.url("guten tag"),
            "https://www.deepl.com/translator#xx/en/guten%20tag"
        );
        let mut raw = bang("raw", "https://example.com/{{{s}}}");
        raw.fmt = Some(Vec::new());
        assert_eq!(raw.url("a b"), "https://example.com/a b");
        assert_eq!(raw.url(""), "https://example.com/");
    }

    #[test]
    fn config_bangs_win_over_built_in_ones() {
        let custom = [bang("yt", "https://invidious.example/search?q={{{s}}}")];
        let found = find("!yt cats", &custom).unwrap();
        assert_eq!(found.bang.url(&found.query), "https://invidious.example/search?q=cats");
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
