//! Ranks app, file, calculator, URL, command and web search results.

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as MatcherConfig, Matcher, Utf32Str};

use crate::bangs::{self, Bang};
use crate::calc;
use crate::commands::Command;
use crate::config::Config;
use crate::files::FileHit;
use crate::history::History;
use crate::indexer::AppEntry;
use crate::util;

const MAX_APP_RESULTS: usize = 40;
/// Shortest query that also searches files when it has no `?` prefix.
const MIN_MIXED_FILE_QUERY: usize = 3;
/// Bangs suggested next to the usual results while one is being typed.
const BANG_SUGGESTIONS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    App,
    File,
    Folder,
    Calc,
    Url,
    Shell,
    Web,
    /// A bang such as `!yt cats`, listed with the web search.
    Bang,
    /// A built-in command, such as Wi-Fi.
    Command,
    /// A row from a launcher plugin.
    Plugin,
}

impl Kind {
    /// The section this kind is listed under, from 1. Results show grouped by
    /// section, in the order of each section's best match.
    pub fn section(self) -> u8 {
        match self {
            Kind::App => 1,
            Kind::Command => 2,
            Kind::File | Kind::Folder => 3,
            Kind::Calc => 4,
            Kind::Url => 5,
            Kind::Shell => 6,
            Kind::Web | Kind::Bang => 7,
            Kind::Plugin => 8,
        }
    }

    /// The title above the results of `section`.
    pub fn section_title(section: u8) -> &'static str {
        match section {
            1 => "Apps",
            2 => "Commands",
            3 => "Files and folders",
            4 => "Calculator",
            5 => "Links",
            6 => "Run",
            7 => "Web",
            _ => "Plugins",
        }
    }

    /// Enter action shown beside the selected result.
    pub fn verb(self) -> &'static str {
        match self {
            Kind::App | Kind::File | Kind::Folder | Kind::Url => "Open",
            Kind::Calc => "Copy",
            Kind::Shell => "Run",
            Kind::Web | Kind::Bang => "Search",
            Kind::Command => "Run",
            Kind::Plugin => "Open",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Launch {
        id: String,
        path: Option<String>,
        admin: bool,
    },
    DockPin {
        id: String,
        name: String,
        path: Option<String>,
        pinned: bool,
    },
    SoundView,
    SurfaceBack,
    Update,
    Copy(String),
    Open(String),
    Shell {
        command: String,
        admin: bool,
    },
    Reveal(String),
    Command(Command),
    /// Opens the surface at this index in the surface library.
    Surface(usize),
    /// A launcher result from a plugin, opened with the query that listed it.
    Plugin {
        plugin: crate::plugins::Id,
        query: wisp_plugin_api::Number,
        action: u16,
        after: PluginAfter,
    },
    /// Starts a plugin's keyword mode, as typing its keyword and a space does.
    PluginMode(crate::plugins::Id),
    /// A row that only shows information, such as "Looking for networks…".
    None,
}

/// What Tab opens on a result, besides its list of actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drill {
    WifiNetworks,
    BluetoothDevices,
    AudioOutputs,
}

impl Drill {
    /// The list's name, shown before the query while it is open.
    pub fn title(self) -> &'static str {
        match self {
            Drill::WifiNetworks => "Networks",
            Drill::BluetoothDevices => "Devices",
            Drill::AudioOutputs => "Output devices",
        }
    }

    pub fn glyph(self) -> &'static str {
        match self {
            Drill::WifiNetworks => crate::commands::glyph::WIFI,
            Drill::BluetoothDevices => crate::commands::glyph::BLUETOOTH,
            Drill::AudioOutputs => crate::commands::glyph::SPEAKER,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResultItem {
    pub kind: Kind,
    pub title: String,
    pub subtitle: String,
    /// DirectWrite highlights use UTF-16 `(start, len)` ranges in `title`.
    pub highlights: Vec<(u32, u32)>,
    pub action: Action,
    /// Key into the icon map. Results without an icon show a glyph.
    pub icon: Option<String>,
    /// Segoe Fluent Icons glyph. Without one, the kind's glyph is used.
    pub glyph: Option<&'static str>,
    /// The Enter label. Without one, the kind's verb is used.
    pub verb: Option<&'static str>,
    pub drill: Option<Drill>,
    /// A plugin row's extra actions, listed on Tab.
    pub more: Vec<ResultItem>,
}

/// What the launcher does once a plugin result's action is sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginAfter {
    Close,
    /// Stays open and asks the plugin again.
    Stay,
    /// Stays open with this text after the keyword.
    Fill(String),
}

impl ResultItem {
    pub fn new(kind: Kind, title: impl Into<String>, subtitle: impl Into<String>, action: Action) -> Self {
        ResultItem {
            kind,
            title: title.into(),
            subtitle: subtitle.into(),
            highlights: Vec::new(),
            action,
            icon: None,
            glyph: None,
            verb: None,
            drill: None,
            more: Vec::new(),
        }
    }

    pub fn glyph(mut self, glyph: &'static str) -> Self {
        self.glyph = Some(glyph);
        self
    }

    pub fn verb(mut self, verb: &'static str) -> Self {
        self.verb = Some(verb);
        self
    }

    /// The Enter label shown beside the selected result.
    pub fn enter_label(&self) -> &'static str {
        self.verb.unwrap_or(self.kind.verb())
    }

    /// Whether Tab can open a list for this result.
    pub fn has_more(&self) -> bool {
        !self.more.is_empty()
            || self.drill.is_some()
            || matches!(
                self.action,
                Action::Surface(_) | Action::Launch { .. } | Action::Command(Command::FocusWindow(_))
            )
            || matches!(&self.action, Action::Shell { command, .. } if !command.is_empty())
            || self.path().is_some()
    }

    /// The list Tab opens: the result's actions. Empty if it has none.
    pub fn actions(&self) -> Vec<ResultItem> {
        if !self.more.is_empty() {
            return self.more.clone();
        }
        let mut actions = Vec::new();
        let item = |title: &str, action: Action| ResultItem::new(self.kind, title, self.title.clone(), action);
        match &self.action {
            Action::Launch { id, path, .. } => {
                actions.push(item("Open", self.action.clone()).glyph("\u{E8A7}").verb("Open"));
                let admin = Action::Launch {
                    id: id.clone(),
                    path: path.clone(),
                    admin: true,
                };
                actions.push(item("Run as administrator", admin).glyph("\u{E7EF}").verb("Run"));
            }
            Action::Shell { command, .. } if !command.is_empty() => {
                actions.push(item("Run", self.action.clone()).glyph("\u{E756}").verb("Run"));
                let admin = Action::Shell {
                    command: command.clone(),
                    admin: true,
                };
                actions.push(item("Run as administrator", admin).glyph("\u{E7EF}").verb("Run"));
            }
            Action::Command(Command::FocusWindow(hwnd)) => {
                actions.push(item("Switch to", self.action.clone()).glyph("\u{E8A7}").verb("Switch"));
                let close = Action::Command(Command::CloseWindow(*hwnd));
                actions.push(
                    item("Close window", close)
                        .glyph(crate::commands::glyph::CLOSE)
                        .verb("Close"),
                );
            }
            Action::Open(_) if self.path().is_some() => {
                actions.push(item("Open", self.action.clone()).glyph("\u{E8A7}").verb("Open"));
            }
            _ => {}
        }
        if let Some(path) = self.path() {
            let reveal = Action::Reveal(path.into());
            actions.push(item("Open file location", reveal).glyph("\u{E838}").verb("Open"));
            actions.push(
                item("Copy path", Action::Copy(path.into()))
                    .glyph("\u{E8C8}")
                    .verb("Copy"),
            );
        }
        actions
    }

    /// IDs and files the dock can pin from the launcher's actions.
    pub fn dock_pin_target(&self) -> Option<(&str, Option<&str>)> {
        match &self.action {
            Action::Launch { id, path, .. } => Some((id, path.as_deref())),
            Action::Open(path) if self.kind == Kind::File && crate::launch::has_extension(path, "lnk") => {
                Some((path, Some(path)))
            }
            _ => None,
        }
    }

    pub fn dock_action(&self, pinned: bool) -> Option<ResultItem> {
        let (id, path) = self.dock_pin_target()?;
        Some(
            ResultItem::new(
                Kind::App,
                if pinned { "Unpin from dock" } else { "Pin to dock" },
                self.title.clone(),
                Action::DockPin {
                    id: id.into(),
                    name: self.title.clone(),
                    path: path.map(str::to_owned),
                    pinned: !pinned,
                },
            )
            .glyph("\u{E718}")
            .verb(if pinned { "Unpin" } else { "Pin" }),
        )
    }

    /// Filesystem path of the result, for "Show in File Explorer" and "Copy path".
    pub fn path(&self) -> Option<&str> {
        match (&self.kind, &self.action) {
            (Kind::App, Action::Launch { path, .. }) => path.as_deref(),
            (Kind::File | Kind::Folder, Action::Open(path)) => Some(path),
            _ => None,
        }
    }
}

/// Which files a query searches, besides its other results.
#[derive(Debug, PartialEq, Eq)]
pub enum FileScope<'a> {
    None,
    /// Files appear after apps.
    Mixed(&'a str),
    /// The query starts with `?`: files only.
    Only(&'a str),
}

impl<'a> FileScope<'a> {
    /// `results` are the query's results without files. A query that already
    /// produced a calculator, URL or command result does not search files, nor
    /// does one with a bang. A bang still being typed, such as `!gith`, does.
    pub fn of(query: &'a str, results: &[ResultItem], custom: &[Bang]) -> FileScope<'a> {
        let query = query.trim();
        if let Some(rest) = query.strip_prefix('?') {
            let rest = rest.trim();
            return if rest.is_empty() {
                FileScope::None
            } else {
                FileScope::Only(rest)
            };
        }
        let special = results
            .iter()
            .any(|r| matches!(r.kind, Kind::Calc | Kind::Url | Kind::Shell));
        if special || query.chars().count() < MIN_MIXED_FILE_QUERY || bangs::find(query, custom).is_some() {
            FileScope::None
        } else {
            FileScope::Mixed(query)
        }
    }
}

/// Fuzzy name matching shared by app and file search.
pub struct NameMatcher {
    matcher: Matcher,
    buf: Vec<char>,
    indices: Vec<u32>,
}

impl NameMatcher {
    pub fn new() -> Self {
        Self {
            matcher: Matcher::new(MatcherConfig::DEFAULT),
            buf: Vec::new(),
            indices: Vec::new(),
        }
    }

    #[cfg(test)]
    fn score(&mut self, pattern: &Pattern, text: &str) -> Option<(u32, Vec<(u32, u32)>)> {
        self.score_words(pattern, text, 1)
    }

    /// Returns the score and UTF-16 highlight ranges for a clean match.
    /// Each of `words` query words may match inside a word once, as file
    /// names often hide words mid-word (`2024 report` in `Q32024_bugreporting.pdf`).
    pub fn score_words(&mut self, pattern: &Pattern, text: &str, words: usize) -> Option<(u32, Vec<(u32, u32)>)> {
        let score = self.score_indices(pattern, text, words)?;
        Some((score, utf16_ranges(text, &self.indices)))
    }

    fn score_indices(&mut self, pattern: &Pattern, text: &str, words: usize) -> Option<u32> {
        self.indices.clear();
        let text = haystack(text, &mut self.buf);
        let score = pattern.indices(text, &mut self.matcher, &mut self.indices)?;
        self.indices.sort_unstable();
        self.indices.dedup();
        is_clean_match(text, &self.indices, words.max(1)).then_some(score)
    }

    fn score_app(&mut self, pattern: &Pattern, name: &str) -> Option<u32> {
        self.indices.clear();
        let text = haystack(name, &mut self.buf);
        if pattern.atoms.len() <= 1 {
            let score = pattern.indices(text, &mut self.matcher, &mut self.indices)?;
            return is_compact_app_match(text, &self.indices).then_some(score);
        }
        let mut score = 0;
        for atom in &pattern.atoms {
            let start = self.indices.len();
            score += u32::from(atom.indices(text, &mut self.matcher, &mut self.indices)?);
            if !is_compact_app_match(text, &self.indices[start..]) {
                return None;
            }
        }
        // Each atom appends ordered indices. Different atoms can overlap or
        // match out of order, as in `code visual`.
        self.indices.sort_unstable();
        self.indices.dedup();
        Some(score)
    }
}

pub struct Searcher {
    names: NameMatcher,
    /// App name indices share one allocation until the top results are known.
    app_indices: Vec<u32>,
}

impl Searcher {
    pub fn new() -> Self {
        Self {
            names: NameMatcher::new(),
            app_indices: Vec::new(),
        }
    }

    pub fn search(&mut self, query: &str, apps: &[AppEntry], history: &History, config: &Config) -> Vec<ResultItem> {
        let query = query.trim();
        let now = util::now_secs();
        let mut results = Vec::new();

        if query.is_empty() {
            if config.show_recent {
                let mut recent: Vec<_> = apps
                    .iter()
                    .map(|app| (history.boost(&app.id, now), app))
                    .filter(|(boost, _)| *boost > 0)
                    .collect();
                recent.sort_by_key(|&(boost, _)| std::cmp::Reverse(boost));
                results.extend(
                    recent
                        .into_iter()
                        .take(config.max_results)
                        .map(|(_, app)| app_result(app, Vec::new())),
                );
            }
            return results;
        }

        // File-only queries get their results from the file search worker.
        if query.starts_with('?') {
            return results;
        }

        if let Some(command) = query.strip_prefix('>') {
            let command = command.trim();
            results.push(ResultItem::new(
                Kind::Shell,
                if command.is_empty() {
                    "Type a command to run"
                } else {
                    command
                },
                "Command Prompt · Tab to run as administrator",
                Action::Shell {
                    command: command.into(),
                    admin: false,
                },
            ));
            return results;
        }

        // A bang takes over the query. `!` alone in a word stays the
        // matcher's "not" when it isn't a known bang.
        if let Some(found) = bangs::find(query, &config.bangs) {
            results.push(bang_result(
                found.bang,
                &found.trigger,
                &found.query,
                &config.search_url,
            ));
            // A bang alone, such as `!g`, also lists the bangs that start with it.
            if found.query.is_empty() && !query.contains(char::is_whitespace) {
                results.extend(
                    bangs::suggest(&found.trigger, &config.bangs, config.max_results)
                        .into_iter()
                        .filter(|(_, bang)| !std::ptr::eq(*bang, found.bang))
                        .take(config.max_results.saturating_sub(1))
                        .map(|(trigger, bang)| bang_result(bang, trigger, "", &config.search_url)),
                );
            }
            return results;
        }
        // A bang still being typed, such as `!gith`, only suggests: the bangs
        // it could become go next to the web search, below the usual results.
        let suggested: Vec<ResultItem> = query
            .strip_prefix('!')
            .filter(|p| !p.is_empty() && !p.contains(char::is_whitespace))
            .map(|prefix| {
                bangs::suggest(prefix, &config.bangs, BANG_SUGGESTIONS)
                    .into_iter()
                    .map(|(trigger, bang)| bang_result(bang, trigger, "", &config.search_url))
                    .collect()
            })
            .unwrap_or_default();

        if let Some(value) = calc::evaluate(query) {
            let text = calc::format(value);
            results.push(ResultItem::new(
                Kind::Calc,
                text.clone(),
                format!("{query} · Enter to copy"),
                Action::Copy(text),
            ));
        }

        if let Some(url) = as_url(query) {
            results.push(ResultItem::new(
                Kind::Url,
                url.clone(),
                "Open in browser",
                Action::Open(url),
            ));
        }

        let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
        let lower = query.to_lowercase();
        // Whole-word and acronym ranks need two letters; one letter would only
        // cost time on the broadest queries.
        let single_word = lower.len() > 1 && lower.chars().all(char::is_alphanumeric);
        let rank = |tier, score, app: &AppEntry, order| {
            (
                std::cmp::Reverse(tier),
                std::cmp::Reverse(score + history.boost(&app.id, now)),
                app.name.len(),
                order,
            )
        };
        self.app_indices.clear();
        let mut scored: Vec<_> = apps
            .iter()
            .enumerate()
            .filter_map(|(order, app)| {
                let start = self.app_indices.len();
                let mut best = self.names.score_app(&pattern, &app.name).map(|score| {
                    self.app_indices.extend_from_slice(&self.names.indices);
                    let (tier, prefix) = name_rank(&app.name, &lower, single_word);
                    (tier, score + 40 * u32::from(prefix))
                });
                // Aliases are literal prefixes only: no fuzzy path/extension matches.
                for alias in &app.aliases {
                    if !alias.starts_with(&lower) {
                        continue;
                    }
                    if let Some(score) = self.names.score_indices(&pattern, alias, 1) {
                        let candidate = (2 * u8::from(alias == &lower), score + 40);
                        if best.is_none_or(|rank| candidate > rank) {
                            best = Some(candidate);
                            self.app_indices.truncate(start);
                        }
                    }
                }
                let (tier, score) = best?;
                Some((rank(tier, score, app, order), app, start..self.app_indices.len()))
            })
            .collect();
        if scored.is_empty() && results.is_empty() && lower.len() >= 5 && lower.bytes().all(|b| b.is_ascii_alphabetic())
        {
            // Check equal-length spellings once, only when ordinary search
            // found no app. No new fuzzy passes or temporary strings.
            scored.extend(
                apps.iter()
                    .enumerate()
                    .filter(|(_, app)| {
                        is_transposed(&lower, &app.name) || app.aliases.iter().any(|alias| is_transposed(&lower, alias))
                    })
                    .map(|(order, app)| (rank(0, 0, app, order), app, 0..0)),
            );
        }
        // The input position breaks ties, including at the top-40 boundary.
        if scored.len() > MAX_APP_RESULTS {
            scored.select_nth_unstable_by_key(MAX_APP_RESULTS, |(rank, _, _)| *rank);
            scored.truncate(MAX_APP_RESULTS);
        }
        scored.sort_unstable_by_key(|(rank, _, _)| *rank);
        for (_, app, indices) in scored {
            results.push(app_result(app, utf16_ranges(&app.name, &self.app_indices[indices])));
        }

        results.extend(suggested);
        results.push(ResultItem::new(
            Kind::Web,
            format!("Search the web for \u{201C}{query}\u{201D}"),
            host(&config.search_url).unwrap_or("Web search"),
            Action::Open(config.search_url.replace("{query}", &url_encode(query))),
        ));
        results
    }
}

/// The query is already lowercased. Unicode names need full case conversion,
/// which can change the length of the name.
fn name_rank(name: &str, lower: &str, single_word: bool) -> (u8, bool) {
    if name.is_ascii() {
        let prefix = name
            .get(..lower.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(lower));
        if prefix && name.len() == lower.len() {
            return (2, true);
        }
        if single_word && lower.is_ascii() && ascii_word_or_acronym(name, lower, prefix) {
            return (1, prefix);
        }
        return (0, prefix);
    }
    let name = name.to_lowercase();
    let prefix = name.starts_with(lower);
    if prefix && name.len() == lower.len() {
        return (2, true);
    }
    if single_word {
        let mut letters = lower.chars();
        let mut acronym = lower.chars().nth(1).is_some();
        for word in name
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
        {
            if word == lower {
                return (1, prefix);
            }
            acronym = acronym && letters.next() == word.chars().next();
        }
        if acronym && letters.next().is_none() {
            return (1, prefix);
        }
    }
    (0, prefix)
}

fn ascii_word_or_acronym(name: &str, lower: &str, prefix: bool) -> bool {
    let bytes = name.as_bytes();
    let first = lower.as_bytes()[0];
    // Search for the shortest distinguishing byte before checking the word.
    // str's ASCII character search skips over spans without that byte.
    let whole_word = |start: usize| {
        let end = start + lower.len();
        (start == 0 || !bytes[start - 1].is_ascii_alphanumeric())
            && !bytes.get(end).is_some_and(u8::is_ascii_alphanumeric)
            && bytes
                .get(start..end)
                .is_some_and(|word| word.eq_ignore_ascii_case(lower.as_bytes()))
    };
    if prefix && whole_word(0) {
        return true;
    }
    let upper = first.to_ascii_uppercase();
    if name.match_indices(char::from(first)).any(|(i, _)| whole_word(i))
        || (upper != first && name.match_indices(char::from(upper)).any(|(i, _)| whole_word(i)))
    {
        return true;
    }
    lower.len() > 1
        && bytes
            .first()
            .is_some_and(|b| !b.is_ascii_alphanumeric() || b.eq_ignore_ascii_case(&first))
        && bytes
            .split(|b| !b.is_ascii_alphanumeric())
            .filter_map(|word| word.first().map(u8::to_ascii_lowercase))
            .eq(lower.bytes())
}

fn is_transposed(lower: &str, name: &str) -> bool {
    if lower.len() != name.len() {
        return false;
    }
    let query = lower.as_bytes();
    let name = name.as_bytes();
    let Some(i) = query.iter().zip(name).position(|(a, b)| !a.eq_ignore_ascii_case(b)) else {
        return false;
    };
    i + 1 < name.len()
        && query[i].eq_ignore_ascii_case(&name[i + 1])
        && query[i + 1].eq_ignore_ascii_case(&name[i])
        && query[i + 2..].eq_ignore_ascii_case(&name[i + 2..])
}

/// Searches `bang`'s site for `query`, or opens the site without one.
fn bang_result(bang: &Bang, trigger: &str, query: &str, search_url: &str) -> ResultItem {
    let url = bang.url(query, search_url);
    // A site search names its site, not the search engine.
    let site = if bang.searches_the_web() { None } else { host(&url) };
    let place = format!("!{trigger} \u{00B7} {}", site.unwrap_or(&bang.d));
    if query.is_empty() {
        ResultItem::new(Kind::Bang, format!("Open {}", bang.name()), place, Action::Open(url)).verb("Open")
    } else {
        ResultItem::new(
            Kind::Bang,
            format!("Search {} for \u{201C}{query}\u{201D}", bang.name()),
            place,
            Action::Open(url),
        )
    }
}

fn app_result(app: &AppEntry, highlights: Vec<(u32, u32)>) -> ResultItem {
    let mut item = ResultItem::new(
        Kind::App,
        app.name.clone(),
        // Where the app comes from, in a word or two; "App" when Windows has no place.
        app.path
            .as_deref()
            .or(app.location.as_deref())
            .map_or_else(|| "App".into(), app_place),
        Action::Launch {
            id: app.id.clone(),
            path: app.path.clone(),
            admin: false,
        },
    );
    item.highlights = highlights;
    item.icon = Some(app.id.clone());
    item
}

/// A short name for where an app lives: its folder under Program Files or the
/// user's Programs ("Epic Games"), "Windows" for system apps, "Microsoft
/// Store" for packaged ones, else the folder that holds it.
fn app_place(path: &str) -> String {
    if path.starts_with("::") || path.starts_with("shell:") {
        return "Windows".into();
    }
    let parts: Vec<&str> = path.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
    let is = |i: usize, name: &str| parts.get(i).is_some_and(|p| p.eq_ignore_ascii_case(name));
    if let Some(i) = (0..parts.len()).find(|&i| is(i, "WindowsApps")) {
        return if i + 1 < parts.len() {
            "Microsoft Store"
        } else {
            "Windows"
        }
        .into();
    }
    for root in ["Program Files", "Program Files (x86)", "Programs"] {
        // The vendor's folder, when the app sits inside one.
        if let Some(i) = (0..parts.len()).find(|&i| is(i, root))
            && i + 2 < parts.len()
        {
            return parts[i + 1].into();
        }
    }
    if is(1, "Windows") {
        return "Windows".into();
    }
    match parts.len() {
        0 | 1 => path.into(),
        n => parts[n - 2].into(),
    }
}

pub fn file_result(hit: FileHit) -> ResultItem {
    let kind = if hit.is_folder { Kind::Folder } else { Kind::File };
    let mut item = ResultItem::new(kind, hit.name, hit.path.clone(), Action::Open(hit.path));
    item.highlights = hit.highlights;
    // Programs and shortcuts show their own icon, as apps do. Other files and
    // folders draw Wisp's file and folder icons.
    item.icon = crate::files::is_per_file_icon(&hit.icon_key).then_some(hit.icon_key);
    item
}

/// Uses `char` indices to match `text.chars()` when computing highlights.
/// `Utf32Str::new` uses grapheme indices, which differ for combining marks.
fn haystack<'a>(text: &'a str, buf: &'a mut Vec<char>) -> Utf32Str<'a> {
    if text.is_ascii() {
        Utf32Str::Ascii(text.as_bytes())
    } else {
        buf.clear();
        buf.extend(text.chars());
        Utf32Str::Unicode(buf)
    }
}

/// Allows at most `allowed` groups of consecutive matched characters to start
/// within a word. With one, accepts `vsc` for Visual Studio Code and rejects
/// `code` for Recorder. `char_indices` must be sorted and distinct.
fn is_clean_match(text: Utf32Str<'_>, char_indices: &[u32], mut allowed: usize) -> bool {
    let mut next = 0;
    for &index in char_indices {
        let index = index as usize;
        // A run starts at a matched character that follows an unmatched one.
        if index != next && is_mid_word(text, index) {
            if allowed == 0 {
                return false;
            }
            allowed -= 1;
        }
        next = index + 1;
    }
    true
}

fn is_mid_word(text: Utf32Str<'_>, i: usize) -> bool {
    match text {
        Utf32Str::Ascii(text) => {
            let previous = text[i - 1];
            previous.is_ascii_alphanumeric() && !(previous.is_ascii_lowercase() && text[i].is_ascii_uppercase())
        }
        Utf32Str::Unicode(text) => {
            let previous = text[i - 1];
            previous.is_alphanumeric() && !(previous.is_lowercase() && text[i].is_uppercase())
        }
    }
}

fn is_compact_app_match(text: Utf32Str<'_>, indices: &[u32]) -> bool {
    let [first, .., last] = *indices else { return true };
    // Contiguous text and runs at word starts cover literal matches,
    // acronyms and abbreviations made of several word prefixes.
    if (last - first) as usize + 1 == indices.len() || is_clean_match(text, indices, 0) {
        return true;
    }
    // A gap within a word can be a typo, but it cannot connect several words.
    is_clean_match(text, indices, 1) && (first as usize + 1..=last as usize).all(|i| is_mid_word(text, i))
}

/// DirectWrite needs UTF-16 ranges rather than the matcher's `char` indices.
fn utf16_ranges(text: &str, char_indices: &[u32]) -> Vec<(u32, u32)> {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    let mut add = |offset, len| match ranges.last_mut() {
        Some((start, length)) if *start + *length == offset => *length += len,
        _ => ranges.push((offset, len)),
    };
    if text.is_ascii() {
        for &index in char_indices {
            add(index, 1);
        }
    } else {
        let mut wanted = char_indices.iter().peekable();
        let mut offset = 0;
        for (i, c) in text.chars().enumerate() {
            if wanted.peek().is_none() {
                break;
            }
            let len = c.len_utf16() as u32;
            if wanted.next_if(|&&w| w as usize == i).is_some() {
                add(offset, len);
            }
            offset += len;
        }
    }
    ranges
}

fn as_url(query: &str) -> Option<String> {
    if query.contains(|c: char| c.is_whitespace() || c.is_control() || c == '\\') {
        return None;
    }
    let starts_with = |prefix: &str| {
        query
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    if starts_with("https://") || starts_with("http://") {
        return Some(query.into());
    }
    if starts_with("www.") && query.len() > 4 {
        return Some(format!("https://{query}"));
    }
    // Without a scheme, only common web endings count, so file names such as
    // `lib.rs`, `main.go` or `notes.txt` stay searches.
    const ENDINGS: &str = "ai app au be biz blog br ca cc ch cloud cn co com de dev dk edu es eu fi fm fr gg gov \
        info io it jp kr link me net nl no nz org page pl pt ru se site store tech tv uk us wiki xyz";
    let host = query.split(['/', '?', '#']).next()?;
    let (labels, tld) = host.rsplit_once('.')?;
    let known = ENDINGS
        .split_ascii_whitespace()
        .any(|ending| tld.eq_ignore_ascii_case(ending));
    (known
        && labels.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }))
    .then(|| format!("https://{query}"))
}

fn host(url: &str) -> Option<&str> {
    let rest = url.split("://").nth(1)?;
    rest.split(['/', '?']).next()
}

fn url_encode(s: &str) -> String {
    bangs::encode(s, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugin_rows_extra_actions_are_its_tab_list() {
        let plugin = crate::plugins::Id::parse("notes@wisp").unwrap();
        let open = |action, after| Action::Plugin {
            plugin,
            query: wisp_plugin_api::Number::MIN,
            action,
            after,
        };
        let mut row = ResultItem::new(Kind::Plugin, "buy milk", "Copy", open(1, PluginAfter::Close));
        assert!(!row.has_more());
        row.more = vec![
            ResultItem::new(
                Kind::Plugin,
                "Edit",
                "buy milk",
                open(2, PluginAfter::Fill("buy milk".into())),
            ),
            ResultItem::new(Kind::Plugin, "Delete", "buy milk", open(3, PluginAfter::Stay)),
        ];
        assert!(row.has_more());
        let titles: Vec<_> = row.actions().into_iter().map(|action| action.title).collect();
        assert_eq!(titles, ["Edit", "Delete"]);
    }

    #[test]
    fn apps_show_a_short_place() {
        for (path, place) in [
            ("::{52205FD8-5DFB-447D-801A-D0B52F2E83E1}", "Windows"),
            (r"C:\Windows\explorer.exe", "Windows"),
            (r"C:\WINDOWS\system32\eventvwr.msc", "Windows"),
            (
                r"C:\Program Files (x86)\Epic Games\Launcher\Portal\Binaries\Win32\EpicGamesLauncher.exe",
                "Epic Games",
            ),
            (r"C:\Program Files\Everything\Everything.exe", "Everything"),
            (
                r"C:\Users\me\AppData\Local\Programs\Microsoft VS Code\Code.exe",
                "Microsoft VS Code",
            ),
            (
                r"C:\Program Files\WindowsApps\Microsoft.Paint_11.2_x64__8wekyb3d8bbwe",
                "Microsoft Store",
            ),
            (r"D:\Tools\nvim\bin\nvim.exe", "bin"),
            (r"C:\Program Files\app.exe", "Program Files"),
        ] {
            assert_eq!(app_place(path), place, "{path}");
        }
    }

    #[test]
    fn file_names_allow_one_mid_word_match_per_word() {
        let mut matcher = NameMatcher::new();
        let pattern = Pattern::parse("2024 report", CaseMatching::Ignore, Normalization::Smart);
        assert!(matcher.score(&pattern, "Q32024_bugreporting.pdf").is_none());
        assert!(matcher.score_words(&pattern, "Q32024_bugreporting.pdf", 2).is_some());
        let scattered = Pattern::parse("rpt", CaseMatching::Ignore, Normalization::Smart);
        assert!(matcher.score_words(&scattered, "bugreporting.pdf", 1).is_none());
    }

    fn app(name: &str) -> AppEntry {
        AppEntry {
            shortcut: None,
            location: None,
            aliases: Vec::new(),
            name: name.into(),
            id: name.into(),
            path: None,
        }
    }

    #[test]
    fn keeps_input_order_for_ties_at_the_app_limit() {
        let apps: Vec<_> = (0..60)
            .map(|i| AppEntry {
                id: format!("notebook-{i}"),
                ..app("Notebook")
            })
            .collect();
        let actual = Searcher::new().search("note", &apps, &History::default(), &Config::default());
        assert_eq!(actual.len(), MAX_APP_RESULTS + 1);
        for (result, app) in actual.iter().zip(&apps[..MAX_APP_RESULTS]) {
            assert_eq!(result.icon.as_deref(), Some(app.id.as_str()));
            assert_eq!(result.highlights, [(0, 4)]);
        }
        assert_eq!(actual.last().unwrap().kind, Kind::Web);
    }

    #[test]
    #[ignore = "release search microbenchmark"]
    fn typing_microbenchmark() {
        use std::hint::black_box;
        use std::time::{Duration, Instant};

        let products = [
            "Adobe Acrobat",
            "Autodesk Fusion",
            "Bitwarden",
            "Blender",
            "DaVinci Resolve",
            "Docker Desktop",
            "Epic Games",
            "Firefox",
            "GitHub Desktop",
            "Google Chrome",
            "JetBrains Rider",
            "LibreOffice",
            "Microsoft Office",
            "Mozilla Thunderbird",
            "NVIDIA",
            "Notion",
            "OBS Studio",
            "OneNote",
            "PowerShell",
            "Python",
            "Razer Synapse",
            "Samsung Magician",
            "Visual Studio",
            "VMware Workstation",
            "Windows",
            "Zoom",
        ];
        let tools = [
            "Assistant",
            "Configuration",
            "Console",
            "Diagnostics",
            "Editor",
            "Installer",
            "Network Utility",
            "Notes",
            "Recovery",
            "Settings",
            "Tools",
            "Update Manager",
        ];
        let mut apps: Vec<_> = products
            .iter()
            .flat_map(|product| tools.iter().map(move |tool| app(&format!("{product} {tool}"))))
            .collect();
        for name in [
            "Notepad",
            "Notepad++",
            "Sticky Notes",
            "Visual Studio Code",
            "Windows Terminal",
            "Café Tools",
            "日本語 Editor",
            "WiFi Analyzer",
        ] {
            apps.push(app(name));
        }
        apps.push(AppEntry {
            aliases: vec!["cmd".into()],
            ..app("Command Prompt")
        });
        for app in &mut apps {
            let path = format!(r"C:\Program Files\{}\launcher.exe", app.name);
            app.path = Some(path);
        }

        let state = crate::commands::State {
            windows: vec![crate::commands::open_windows::Window {
                hwnd: 1,
                title: "Wisp – Visual Studio Code".into(),
                exe: r"C:\Program Files\Microsoft VS Code\Code.exe".into(),
            }],
            ..Default::default()
        };
        let history = History::default();
        let config = Config::default();
        let mut matcher = NameMatcher::new();
        let mut searcher = Searcher::new();
        let mut queries = Vec::new();
        for word in [
            "note",
            "vsc",
            "cmd",
            "wifi off",
            "sqrt(2)*10",
            "!yt cats",
            "?invoice",
            "w code",
        ] {
            for end in word.char_indices().skip(1).map(|(i, _)| i).chain([word.len()]) {
                let query = &word[..end];
                if !queries.contains(&query) {
                    queries.push(query);
                }
            }
        }

        let mut samples = vec![Vec::new(); queries.len()];
        println!(
            "{} apps, 7 batches of 100 typing sequences, median us per keystroke",
            apps.len()
        );
        println!("query                     matcher       result build");
        for batch in 0..8 {
            let mut times = vec![(Duration::ZERO, Duration::ZERO); queries.len()];
            for _ in 0..100 {
                for (query, (matching, building)) in queries.iter().zip(&mut times) {
                    let query = black_box(*query);
                    let start = Instant::now();
                    let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
                    for app in &apps {
                        black_box(
                            matcher
                                .score_app(&pattern, &app.name)
                                .map(|score| (score, utf16_ranges(&app.name, &matcher.indices))),
                        );
                    }
                    *matching += start.elapsed();

                    let start = Instant::now();
                    let mut results = crate::commands::search(query, &state);
                    if !crate::commands::is_window_query(query) {
                        results.extend(searcher.search(query, &apps, &history, &config));
                    }
                    black_box(FileScope::of(query, &results, &config.bangs));
                    black_box(results);
                    *building += start.elapsed();
                }
            }
            if batch > 0 {
                for (sample, time) in samples.iter_mut().zip(times) {
                    sample.push(time);
                }
            }
        }
        for (query, sample) in queries.iter().zip(&mut samples) {
            sample.sort_unstable_by_key(|&(matching, _)| matching);
            let matching = sample[3].0;
            sample.sort_unstable_by_key(|&(_, building)| building);
            let building = sample[3].1;
            println!(
                "{query:<23?} {:9.2} {:18.2}",
                matching.as_secs_f64() * 1e4,
                building.as_secs_f64() * 1e4
            );
        }
    }

    #[test]
    fn ranks_literal_aliases_without_path_or_extension_noise() {
        let mut cmd = app("Ukazni Poziv");
        cmd.aliases = vec!["cmd".into()];
        let mut task = app("Upravitelj opravil");
        task.aliases = vec!["taskmgr".into()];
        let mut calc = app("Racunalo");
        calc.aliases = vec!["calc".into()];
        let apps = [app("cmd helper"), cmd, task, calc];
        let mut searcher = Searcher::new();
        let mut titles = |query: &str| -> Vec<String> {
            searcher
                .search(query, &apps, &History::default(), &Config::default())
                .into_iter()
                .filter(|r| r.kind == Kind::App)
                .map(|r| r.title)
                .collect()
        };
        assert_eq!(titles("CMD")[0], "Ukazni Poziv");
        assert_eq!(titles("task"), ["Upravitelj opravil"]);
        assert_eq!(titles("mgr"), Vec::<String>::new());
        assert_eq!(titles("exe"), Vec::<String>::new());
        assert_eq!(titles("system32"), Vec::<String>::new());
        assert!(!titles("c").contains(&"Upravitelj opravil".into()));
        let results = searcher.search("cmd", &apps, &History::default(), &Config::default());
        assert!(results[0].highlights.is_empty());
    }

    #[test]
    fn ranks_and_highlights_apps() {
        let apps = [
            app("Visual Studio Code"),
            app("Notepad"),
            app("Visual Studio Installer"),
        ];
        let mut searcher = Searcher::new();
        let results = searcher.search("vsc", &apps, &History::default(), &Config::default());
        assert_eq!(results[0].title, "Visual Studio Code");
        assert_eq!(results[0].highlights, vec![(0, 1), (7, 1), (14, 1)]);
        assert_eq!(results.last().unwrap().kind, Kind::Web);

        let apps = [
            app("Visual Studio Code"),
            app("Sound Recorder"),
            app("Command Palette"),
            app("Windows Terminal"),
            app("Notepad"),
            app("Google Chrome"),
            app("Character Map"),
        ];
        let mut titles = |query: &str| -> Vec<String> {
            searcher
                .search(query, &apps, &History::default(), &Config::default())
                .into_iter()
                .filter(|r| r.kind == Kind::App)
                .map(|r| r.title)
                .collect()
        };
        assert_eq!(titles("code"), ["Visual Studio Code"]);
        assert_eq!(titles("note"), ["Notepad"]);
        assert_eq!(titles("pad"), ["Notepad"]);
        assert_eq!(titles("chr"), ["Google Chrome", "Character Map"]);
        assert_eq!(titles("chrme"), ["Google Chrome"]);
    }

    #[test]
    fn chooses_when_queries_search_files() {
        let mut searcher = Searcher::new();
        let (h, c) = (History::default(), Config::default());
        let scope = |q: &'static str, s: &mut Searcher| {
            let results = s.search(q, &[], &h, &c);
            match FileScope::of(q, &results, &[]) {
                FileScope::None => "none".to_string(),
                FileScope::Mixed(f) => format!("mixed:{f}"),
                FileScope::Only(f) => format!("only:{f}"),
            }
        };
        assert_eq!(scope("readme", &mut searcher), "mixed:readme");
        assert_eq!(scope("re", &mut searcher), "none");
        assert_eq!(scope("? re", &mut searcher), "only:re");
        assert_eq!(scope("?", &mut searcher), "none");
        assert_eq!(scope("2 + 2", &mut searcher), "none");
        assert_eq!(scope("> dir", &mut searcher), "none");
        assert_eq!(scope("www.example.com", &mut searcher), "none");
        assert!(searcher.search("?resume", &[app("Resume Builder")], &h, &c).is_empty());
    }

    #[test]
    fn matches_fzf_style_operators() {
        let apps = [
            app("Visual Studio Code"),
            app("Windows Terminal"),
            app("Microsoft Edge"),
            app("Edge Fixture Tools"),
        ];
        let mut searcher = Searcher::new();
        let mut titles = |query: &str| -> Vec<String> {
            searcher
                .search(query, &apps, &History::default(), &Config::default())
                .into_iter()
                .filter(|r| r.kind == Kind::App)
                .map(|r| r.title)
                .collect()
        };
        assert_eq!(titles("^vis"), ["Visual Studio Code"]);
        assert_eq!(titles("terminal$"), ["Windows Terminal"]);
        assert_eq!(titles("'edge"), ["Microsoft Edge", "Edge Fixture Tools"]);
        assert_eq!(titles("'edge !fixture"), ["Microsoft Edge"]);
    }

    #[test]
    fn highlights_unicode_app_names() {
        let apps = [app("e\u{301}ab"), app("Café Tools"), app("日本語 Editor")];
        let mut searcher = Searcher::new();
        let (h, c) = (History::default(), Config::default());
        for query in ["b", "ab", "cafe", "tools", "editor", "日本"] {
            searcher.search(query, &apps, &h, &c);
        }
        let results = searcher.search("ab", &apps, &h, &c);
        assert_eq!(results[0].title, "e\u{301}ab");
        assert_eq!(results[0].highlights, vec![(2, 2)]);
    }

    #[test]
    fn handles_calculations_commands_urls_and_empty_queries() {
        let mut searcher = Searcher::new();
        let (h, c) = (History::default(), Config::default());
        assert_eq!(searcher.search("2+2", &[], &h, &c)[0].title, "4");
        assert_eq!(searcher.search("> dir", &[], &h, &c)[0].kind, Kind::Shell);
        assert_eq!(
            searcher.search("www.rust-lang.org", &[], &h, &c)[0].title,
            "https://www.rust-lang.org"
        );
        assert!(searcher.search("", &[app("Notepad")], &h, &c).is_empty());
    }

    #[test]
    fn counts_runs_that_start_inside_a_word() {
        let is_clean_match =
            |text: &str, indices: &[u32], allowed| is_clean_match(haystack(text, &mut Vec::new()), indices, allowed);
        // Word starts: the first character, after a non-alphanumeric one, and a camelCase hump.
        assert!(is_clean_match("Visual Studio Code", &[0, 7, 14], 0));
        assert!(is_clean_match("OneNote", &[3, 4, 5, 6], 0));
        assert!(is_clean_match("7-Zip", &[2, 3], 0));
        assert!(is_clean_match("Notepad", &[], 0));
        // "ecor" starts inside "Recorder": one run.
        assert!(!is_clean_match("Sound Recorder", &[7, 8, 9, 10], 0));
        assert!(is_clean_match("Sound Recorder", &[7, 8, 9, 10], 1));
        // Two separate runs inside words.
        assert!(!is_clean_match("Q32024_bugreporting.pdf", &[2, 3, 4, 5, 10, 11, 12], 1));
        assert!(is_clean_match("Q32024_bugreporting.pdf", &[2, 3, 4, 5, 10, 11, 12], 2));
        // Indices count characters, not bytes.
        assert!(is_clean_match("Café Tools", &[5, 6], 0));
        assert!(!is_clean_match("Café Tools", &[3], 0));
    }

    #[test]
    fn bangs_take_over_the_query_and_skip_files() {
        let mut searcher = Searcher::new();
        let (h, c) = (History::default(), Config::default());
        let apps = [app("YouTube Music"), app("Catalog")];
        for query in ["!yt cats", "cats !yt"] {
            let results = searcher.search(query, &apps, &h, &c);
            assert_eq!(results.len(), 1, "{query}");
            assert_eq!(results[0].kind, Kind::Bang);
            assert_eq!(results[0].title, "Search YouTube for \u{201C}cats\u{201D}");
            assert_eq!(results[0].subtitle, "!yt \u{00B7} www.youtube.com");
            assert_eq!(
                results[0].action,
                Action::Open("https://www.youtube.com/results?search_query=cats".into())
            );
            assert_eq!(FileScope::of(query, &results, &[]), FileScope::None);
        }
        // A bang alone opens the site, and lists the bangs that start with it.
        let results = searcher.search("!g", &[], &h, &c);
        assert_eq!(results[0].title, "Open Google");
        assert_eq!(results[0].enter_label(), "Open");
        assert_eq!(results[0].action, Action::Open("https://www.google.com/".into()));
        assert!(results.len() > 1 && results[1..].iter().all(|r| r.title != "Open Google"));
        // Yahoo owns the exact trigger, with YouTube first among suggestions.
        let config = Config {
            max_results: 2,
            ..Config::default()
        };
        let results = searcher.search("!y", &[], &h, &config);
        assert_eq!(
            results.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(),
            ["Open Yahoo!", "Open YouTube"]
        );
        // While a trigger is typed, matching bangs show.
        let results = searcher.search("!gm", &[], &h, &c);
        assert!(results.iter().any(|r| r.title == "Open Google Maps"));
        // A bang still being typed only suggests, below the usual results,
        // and keeps the file search.
        // `!gith` is still the matcher's "not gith" for apps, as before bangs.
        let results = searcher.search("!gith", &[app("GitHub Desktop"), app("Notepad")], &h, &c);
        let titles: Vec<&str> = results.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles.first(), Some(&"Notepad"), "{titles:?}");
        assert!(titles.contains(&"Open GitHub"), "{titles:?}");
        assert_eq!(results.last().unwrap().kind, Kind::Web);
        assert_eq!(FileScope::of("!gith", &results, &[]), FileScope::Mixed("!gith"));
        // An unknown bang keeps the matcher's "not" and the web search.
        let results = searcher.search("cat !music", &apps, &h, &c);
        assert_eq!(results[0].title, "Catalog");
        assert_eq!(results.last().unwrap().kind, Kind::Web);
        // Config bangs win.
        let config = Config {
            bangs: vec![Bang {
                t: "yt".into(),
                s: "Invidious".into(),
                u: "https://yt.example/search?q={{{s}}}".into(),
                ..Bang::default()
            }],
            ..Config::default()
        };
        let results = searcher.search("!yt cats", &[], &h, &config);
        assert_eq!(
            results[0].action,
            Action::Open("https://yt.example/search?q=cats".into())
        );
    }

    #[test]
    fn encodes_urls_extracts_hosts_and_converts_highlights() {
        assert_eq!(url_encode("a b&c"), "a+b%26c");
        assert_eq!(host("https://www.google.com/search?q={query}"), Some("www.google.com"));
        assert_eq!(utf16_ranges("a🎉bc", &[0, 2, 3]), vec![(0, 1), (3, 2)]);
    }
}

#[cfg(test)]
mod dock_action_tests {
    use super::*;
    #[test]
    fn apps_offer_pin_and_unpin_without_a_path() {
        let app = ResultItem::new(
            Kind::App,
            "Store",
            "",
            Action::Launch {
                id: "Package!App".into(),
                path: None,
                admin: false,
            },
        );
        assert!(matches!(
            app.dock_action(false).unwrap().action,
            Action::DockPin {
                pinned: true,
                path: None,
                ..
            }
        ));
        assert_eq!(app.dock_action(true).unwrap().title, "Unpin from dock");
        assert!(
            ResultItem::new(Kind::File, "File", "", Action::Open("file".into()))
                .dock_action(false)
                .is_none()
        );
    }

    #[test]
    fn shortcut_file_results_pin_the_actual_link() {
        let path = r"C:\Work\XYplorer.lnk";
        let shortcut = ResultItem::new(Kind::File, "XYplorer", "", Action::Open(path.into()));
        assert_eq!(shortcut.dock_pin_target(), Some((path, Some(path))));
        assert_eq!(
            shortcut.dock_action(false).unwrap().action,
            Action::DockPin {
                id: path.into(),
                name: "XYplorer".into(),
                path: Some(path.into()),
                pinned: true,
            }
        );
    }
}

#[cfg(test)]
#[path = "search/ranking_tests.rs"]
mod ranking_tests;

#[cfg(test)]
mod more_tests {
    use super::*;

    #[test]
    fn more_matches_available_lists() {
        let mut drill = ResultItem::new(Kind::Command, "Wi-Fi", "", Action::Copy(String::new()));
        drill.drill = Some(Drill::WifiNetworks);
        assert!(drill.has_more());

        let actions = [
            Action::Copy("text".into()),
            Action::Surface(0),
            Action::Launch {
                id: "app".into(),
                path: None,
                admin: false,
            },
            Action::Shell {
                command: String::new(),
                admin: false,
            },
            Action::Shell {
                command: "dir".into(),
                admin: false,
            },
            Action::Open("C:\\file.txt".into()),
            Action::Command(Command::FocusWindow(1)),
        ];
        for action in actions {
            let item = ResultItem::new(Kind::File, "Item", "", action);
            assert_eq!(
                item.has_more(),
                matches!(item.action, Action::Surface(_))
                    || !item.actions().is_empty()
                    || item.dock_action(false).is_some()
            );
        }
    }
}
