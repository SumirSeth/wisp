//! File search on a worker thread, through Everything when it runs and the
//! Windows Search index (`SystemIndex`) otherwise.
//!
//! The index runs two queries: words that start a word in the name, which
//! takes 10–30 ms and is shown at once, then words inside names, which takes
//! 70–200 ms more and is skipped when the first one already fills the list.
//! When the user types faster than queries finish, the worker skips to the
//! latest query.

#[path = "files/everything.rs"]
mod everything;

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use windows::Win32::Foundation::{E_FAIL, HWND};
use windows::Win32::System::Com::*;
use windows::Win32::System::Search::*;
use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName};
use windows::core::{GUID, HSTRING, IUnknown, Interface, Result, w};

use crate::indexer::{self, IconPixels};
use crate::search::NameMatcher;
use crate::util::Wake;
use everything::Everything;

/// The index has no constant for this OLE DB dialect GUID in the `windows` crate.
const DBGUID_DEFAULT: GUID = GUID::from_u128(0xc8b521fb_5cf3_11ce_ade5_00aa0044773d);
/// Rows fetched per index query before filtering and ranking.
const CANDIDATES: usize = 100;
/// Rows asked from Everything. It covers every drive, so the newest 100 are
/// mostly program and temp files, and older files in the user's folders would
/// never be ranked.
const EVERYTHING_CANDIDATES: u32 = 500;
/// Longest path or name read from the index, in UTF-16 units.
const MAX_CHARS: usize = 1024;
/// How long typing must pause before the slow index pass starts.
const PAUSE_BEFORE_SLOW_PASS: Duration = Duration::from_millis(80);
/// How long to wait before trying to reopen an index that failed to open.
const REOPEN_AFTER: Duration = Duration::from_secs(30);
/// Folders under the user profile that hold the user's own files.
const USER_FOLDERS: &[&str] = &["desktop", "documents", "downloads", "pictures", "videos", "music"];
/// File types whose icon differs per file, so the icon is cached per path.
const PER_FILE_ICONS: &[&str] = &["exe", "lnk", "ico", "url", "appref-ms"];

#[derive(Clone)]
pub struct FileHit {
    pub name: String,
    pub path: String,
    pub is_folder: bool,
    /// UTF-16 `(start, len)` ranges in `name` that match the query.
    pub highlights: Vec<(u32, u32)>,
    pub icon_key: String,
}

/// The worker sends each query's results, then a message with any icons it
/// had to load. Icon loading takes longer than the query. An index query can
/// send its results twice: the hits of its first pass, then all hits.
pub struct FileResults {
    pub id: u64,
    /// `None` in the message that carries only icons.
    pub hits: Option<Vec<FileHit>>,
    /// Icons the UI has not received before, by icon key.
    pub icons: Vec<(String, Arc<IconPixels>)>,
}

struct Query {
    id: u64,
    query: String,
    limit: usize,
    exclude: Arc<[String]>,
    /// Ask Everything first, if it runs.
    everything: bool,
}

enum Request {
    Search(Query),
    Cancel,
}

/// What the worker waits for: the next request, or Everything's reply.
enum Message {
    Request(Request),
    Everything(u32, Vec<u8>),
    Stop,
}

/// The worker should end: the launcher is gone.
struct Stop;

pub struct FileSearch {
    messages: Sender<Message>,
    forget: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
}

/// Icons cached for one file (programs, shortcuts), not for a whole file type.
pub fn is_per_file_icon(key: &str) -> bool {
    key.strip_prefix("file:")
        .is_some_and(|rest| !rest.starts_with('.') && rest != "<folder>")
}

impl FileSearch {
    /// Starts the worker. After each result is sent, it posts `notify_msg` to `hwnd`.
    pub fn spawn(hwnd: HWND, notify_msg: u32, results: Sender<FileResults>, icon_size: i32) -> FileSearch {
        let (messages, rx) = channel();
        let replies = messages.clone();
        let forget = Arc::new(AtomicBool::new(false));
        let generation = Arc::new(AtomicU64::new(0));
        let wake = Wake::new(hwnd, notify_msg);
        let (icons, jobs) = channel();
        let icon_results = results.clone();
        let icon_forget = forget.clone();
        let icon_generation = generation.clone();
        let icon_wake = wake;
        let _ = std::thread::Builder::new().name("file icons".into()).spawn(move || {
            load_icons(jobs, icon_results, icon_size, &icon_forget, &icon_generation, || {
                icon_wake.post()
            });
        });
        std::thread::Builder::new()
            .name("file search".into())
            .spawn(move || {
                let output = Output {
                    results,
                    notify: move || wake.post(),
                    icons,
                };
                worker(rx, replies, output)
            })
            .expect("could not start file search thread");
        FileSearch {
            messages,
            forget,
            generation,
        }
    }

    /// The UI dropped its per-file icons: send them again when they're needed.
    pub fn forget_file_icons(&self) {
        self.forget.store(true, Ordering::Release);
    }

    /// Searches file names for `query`. `exclude` lists folder names to skip.
    /// With `everything`, asks Everything if it runs, and the index otherwise.
    pub fn search(&self, query: &str, limit: usize, exclude: Arc<[String]>, everything: bool) -> u64 {
        let id = self.generation.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let _ = self.messages.send(Message::Request(Request::Search(Query {
            id,
            query: query.to_string(),
            limit,
            exclude,
            everything,
        })));
        id
    }

    pub fn cancel(&self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        let _ = self.messages.send(Message::Request(Request::Cancel));
    }
}

impl Drop for FileSearch {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        // The worker holds a sender for Everything's replies, so the channel
        // alone would never tell it to end.
        let _ = self.messages.send(Message::Stop);
    }
}

fn worker(messages: Receiver<Message>, replies: Sender<Message>, output: Output<impl Fn()>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let profile = std::env::var("USERPROFILE").unwrap_or_default().to_lowercase();
    let mut index: Option<Index> = None;
    let mut everything: Option<Everything> = None;
    let mut spawn_failed_at: Option<Instant> = None;
    let mut failed_at: Option<Instant> = None;
    let mut matcher = NameMatcher::new();

    let mut next = next_request(&messages);
    while let Some(request) = next.take() {
        // Only the latest query matters.
        let Ok(newest) = newer(&messages) else { return };
        let Request::Search(request) = newest.unwrap_or(request) else {
            next = next_request(&messages);
            continue;
        };
        let words = words(&request.query);
        if words.is_empty() {
            if !output.send(request.id, Vec::new()) {
                return;
            }
            next = next_request(&messages);
            continue;
        }

        if request.everything {
            match ask_everything(
                &mut everything,
                &mut spawn_failed_at,
                &replies,
                &messages,
                &request,
                &words,
            ) {
                // Everything can cover different drives and return rows filtered out by Wisp.
                Waited::Rows(rows) if !rows.is_empty() => {
                    let hits = rank(&[rows], &request, &profile, &mut matcher);
                    match newer(&messages) {
                        Ok(None) => {}
                        Ok(newest) => {
                            next = newest;
                            continue;
                        }
                        Err(Stop) => return,
                    }
                    if !hits.is_empty() {
                        if !output.send(request.id, hits) {
                            return;
                        }
                        next = next_request(&messages);
                        continue;
                    }
                }
                Waited::Newer(newest) => {
                    next = Some(newest);
                    continue;
                }
                Waited::Stop => return,
                Waited::Rows(_) | Waited::Nothing => {}
            }
        }

        if index.is_none() && failed_at.is_none_or(|t| t.elapsed() > REOPEN_AFTER) {
            match unsafe { Index::open() } {
                Ok(opened) => index = Some(opened),
                Err(e) => {
                    eprintln!("could not open the Windows Search index: {e}");
                    failed_at = Some(Instant::now());
                }
            }
        }

        // Publish prefix hits first, then fill spare rows with the slower substring pass.
        let mut shown = Vec::new();
        for (pass, sql) in sql(&words).into_iter().enumerate() {
            if pass > 0 {
                if index.is_none() || shown.len() >= request.limit {
                    break;
                }
                // The slow pass can't be interrupted, so it waits until typing pauses.
                match newer_within(&messages, PAUSE_BEFORE_SLOW_PASS) {
                    Ok(None) => {}
                    Ok(newest) => {
                        next = newest;
                        break;
                    }
                    Err(Stop) => return,
                }
            }
            let rows = fetch(&mut index, &sql);
            let hits = rank(&[rows], &request, &profile, &mut matcher);
            let previous_len = shown.len();
            append_hits(&mut shown, hits, request.limit);
            if pass > 0 && shown.len() == previous_len {
                continue;
            }
            // Skip sending if a newer query is already waiting.
            match newer(&messages) {
                Ok(None) => {}
                Ok(newest) => {
                    next = newest;
                    break;
                }
                Err(Stop) => return,
            }
            if !output.send(request.id, shown.clone()) {
                return;
            }
        }
        if next.is_none() {
            next = next_request(&messages);
        }
    }
}

/// Blocks until the next query. `None` once the worker should end.
fn next_request(messages: &Receiver<Message>) -> Option<Request> {
    loop {
        match messages.recv() {
            Ok(Message::Request(request)) => return Some(request),
            // A reply that came after the worker stopped waiting for it.
            Ok(Message::Everything(..)) => {}
            Ok(Message::Stop) | Err(_) => return None,
        }
    }
}

/// The latest query that arrives within `wait`, if any.
fn newer_within(messages: &Receiver<Message>, wait: Duration) -> std::result::Result<Option<Request>, Stop> {
    let deadline = Instant::now() + wait;
    loop {
        match messages.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Message::Request(request)) => return newer(messages).map(|newest| Some(newest.unwrap_or(request))),
            Ok(Message::Everything(..)) => {}
            Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => return Err(Stop),
            Err(RecvTimeoutError::Timeout) => return Ok(None),
        }
    }
}

/// The latest query that's already waiting, if any.
fn newer(messages: &Receiver<Message>) -> std::result::Result<Option<Request>, Stop> {
    let mut newest = None;
    loop {
        match messages.try_recv() {
            Ok(Message::Request(request)) => newest = Some(request),
            Ok(Message::Everything(..)) => {}
            Ok(Message::Stop) | Err(TryRecvError::Disconnected) => return Err(Stop),
            Err(TryRecvError::Empty) => return Ok(newest),
        }
    }
}

enum Waited {
    Rows(Vec<Row>),
    /// Everything isn't running, is busy, or sent a malformed reply.
    Nothing,
    Newer(Request),
    Stop,
}

/// Asks Everything and waits for its reply, or for a newer query.
fn ask_everything(
    everything: &mut Option<Everything>,
    spawn_failed_at: &mut Option<Instant>,
    replies: &Sender<Message>,
    messages: &Receiver<Message>,
    request: &Query,
    words: &[String],
) -> Waited {
    if everything.is_none() && spawn_failed_at.is_none_or(|t| t.elapsed() > REOPEN_AFTER) {
        let replies = replies.clone();
        *everything = Everything::spawn(move |id, bytes| {
            let _ = replies.send(Message::Everything(id, bytes));
        });
        *spawn_failed_at = everything.is_none().then(Instant::now);
    }
    let Some(everything) = everything.as_mut() else {
        return Waited::Nothing;
    };
    let Some((id, deadline)) = everything.ask(words, &request.exclude, EVERYTHING_CANDIDATES) else {
        return Waited::Nothing;
    };
    loop {
        match messages.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Message::Everything(got, bytes)) if got == id => {
                return everything.answer(&bytes).map_or(Waited::Nothing, Waited::Rows);
            }
            Ok(Message::Everything(..)) => {}
            Ok(Message::Request(newest)) => {
                everything.cancel();
                return Waited::Newer(newest);
            }
            Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => return Waited::Stop,
            Err(RecvTimeoutError::Timeout) => {
                everything.timed_out();
                return Waited::Nothing;
            }
        }
    }
}

/// Sends results to the UI.
struct Output<F: Fn()> {
    results: Sender<FileResults>,
    notify: F,
    icons: Sender<IconJob>,
}

type IconJob = (u64, Vec<(String, String)>);

impl<F: Fn()> Output<F> {
    /// Publishes hits before handing icon extraction to its own worker.
    fn send(&self, id: u64, hits: Vec<FileHit>) -> bool {
        let paths: Vec<_> = hits
            .iter()
            .filter(|hit| is_per_file_icon(&hit.icon_key))
            .map(|hit| (hit.icon_key.clone(), hit.path.clone()))
            .collect();
        if self
            .results
            .send(FileResults {
                id,
                hits: Some(hits),
                icons: Vec::new(),
            })
            .is_err()
        {
            return false;
        }
        (self.notify)();
        if !paths.is_empty() {
            let _ = self.icons.send((id, paths));
        }
        true
    }
}

fn load_icons(
    jobs: Receiver<IconJob>,
    results: Sender<FileResults>,
    size: i32,
    forget: &AtomicBool,
    generation: &AtomicU64,
    notify: impl Fn(),
) {
    if unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_err() {
        return;
    }
    let mut sent = HashSet::new();
    while let Ok(job) = jobs.recv() {
        let (id, paths) = jobs.try_iter().last().unwrap_or(job);
        if forget.swap(false, Ordering::AcqRel) {
            sent.clear();
        }
        let mut icons = Vec::new();
        for (key, path) in paths {
            if id != generation.load(Ordering::Relaxed) {
                break;
            }
            if !sent.contains(&key)
                && let Some(pixels) = unsafe { load_icon(&path, size) }
            {
                sent.insert(key.clone());
                icons.push((key, Arc::new(pixels)));
            }
        }
        if !icons.is_empty() {
            if results.send(FileResults { id, hits: None, icons }).is_err() {
                break;
            }
            notify();
        }
    }
    unsafe { CoUninitialize() };
}

struct Row {
    name: String,
    path: String,
    is_folder: bool,
}

/// Runs one query. On failure, drops the index so the next query reopens it;
/// the index service may have restarted.
fn fetch(index: &mut Option<Index>, sql: &str) -> Vec<Row> {
    match index.as_ref().map(|ix| unsafe { ix.query(sql) }) {
        Some(Ok(rows)) => rows,
        Some(Err(e)) => {
            eprintln!("file search query failed: {e}");
            *index = None;
            Vec::new()
        }
        None => Vec::new(),
    }
}

/// Drops noise, then orders by name match, user folders, path depth and recency.
/// `passes` holds the rows of each query, each newest first.
fn rank(passes: &[Vec<Row>], request: &Query, profile: &str, matcher: &mut NameMatcher) -> Vec<FileHit> {
    let pattern = Pattern::parse(&request.query, CaseMatching::Ignore, Normalization::Smart);
    let word_count = request.query.split_whitespace().count();
    let mut scored: Vec<_> = passes
        .iter()
        .flat_map(|rows| {
            // Recency counts the same over Everything's 500 rows as over 100.
            let per = rows.len().max(CANDIDATES);
            rows.iter()
                .enumerate()
                .map(move |(position, row)| (position * CANDIDATES / per, row))
        })
        .filter(|(_, row)| !is_excluded(&row.path, &request.exclude))
        .filter_map(|(position, row)| {
            let (name_score, highlights) = matcher.score_words(&pattern, &row.name, word_count)?;
            let recency = (CANDIDATES - position.min(CANDIDATES)) as i64 / 4;
            let (in_user_folder, depth) = location(&row.path, profile);
            let score = name_score as i64 + recency + if in_user_folder { 40 } else { 0 } - 4 * depth.min(10) as i64;
            Some((score, row, highlights))
        })
        .collect();
    scored.sort_by_key(|&(score, ..)| std::cmp::Reverse(score));
    // Only the rows that are shown get a hit of their own.
    let mut seen = HashSet::new();
    scored
        .into_iter()
        .filter(|(_, row, _)| seen.insert(row.path.to_lowercase()))
        .take(request.limit)
        .map(|(_, row, highlights)| FileHit {
            name: row.name.clone(),
            path: row.path.clone(),
            is_folder: row.is_folder,
            highlights,
            icon_key: icon_key(row),
        })
        .collect()
}

/// Keep the published rows in place and fill the remaining slots with new paths.
fn append_hits(shown: &mut Vec<FileHit>, more: Vec<FileHit>, limit: usize) {
    let mut seen: HashSet<_> = shown.iter().map(|hit| hit.path.to_lowercase()).collect();
    let spare = limit.saturating_sub(shown.len());
    shown.extend(
        more.into_iter()
            .filter(|hit| seen.insert(hit.path.to_lowercase()))
            .take(spare),
    );
}

/// True if the file or any folder in `path` starts with a dot, or if any
/// folder in `path` is in `exclude`.
fn is_excluded(path: &str, exclude: &[String]) -> bool {
    let path = Path::new(path);
    let hidden_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with('.'));
    let folders = path.parent().into_iter().flat_map(|p| p.iter());
    hidden_name
        || folders
            .filter_map(|f| f.to_str())
            .any(|folder| folder.starts_with('.') || exclude.iter().any(|e| e.eq_ignore_ascii_case(folder)))
}

/// Whether `path` is in one of the user's own folders, and how many folders
/// deep it is below the user profile.
fn location(path: &str, profile: &str) -> (bool, usize) {
    let lower = path.to_lowercase();
    let Some(rest) = lower.strip_prefix(profile).map(|r| r.trim_start_matches('\\')) else {
        return (false, lower.matches('\\').count());
    };
    let top = rest.split('\\').next().unwrap_or("");
    let in_user_folder = USER_FOLDERS.contains(&top) || top.starts_with("onedrive");
    (in_user_folder, rest.matches('\\').count())
}

fn icon_key(row: &Row) -> String {
    if row.is_folder {
        return "file:<folder>".into();
    }
    let ext = Path::new(&row.path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    if PER_FILE_ICONS.contains(&ext.as_str()) {
        format!("file:{}", row.path.to_lowercase())
    } else {
        format!("file:.{ext}")
    }
}

unsafe fn load_icon(path: &str, size: i32) -> Option<IconPixels> {
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        indexer::load_icon(&item, size)
    }
}

/// An open OLE DB session on the Windows Search index.
struct Index {
    command: ICommandText,
}

/// One row as OLE DB writes it: a status, a byte length and the UTF-16 text,
/// for each of the three selected columns.
#[repr(C)]
struct Column {
    status: u32,
    length: usize,
    value: [u16; MAX_CHARS],
}

#[repr(C)]
struct RowBuffer {
    path: Column,
    name: Column,
    item_type: Column,
}

impl Column {
    /// The column's text. `None` if the index gave no value or cut it short:
    /// it then leaves the length and text of the row before in the buffer.
    fn text(&self) -> Option<String> {
        (self.status == DBSTATUS_S_OK.0 as u32)
            .then(|| String::from_utf16_lossy(&self.value[..(self.length / 2).min(MAX_CHARS)]))
    }
}

impl Index {
    unsafe fn open() -> Result<Index> {
        unsafe {
            let manager: ISearchManager = CoCreateInstance(&CSearchManager, None, CLSCTX_LOCAL_SERVER)?;
            let catalog = manager.GetCatalog(w!("SystemIndex"))?;
            let connection = crate::util::take_co_string(catalog.GetQueryHelper()?.ConnectionString()?)
                .ok_or(windows::core::Error::from(E_FAIL))?;

            let init: IDataInitialize = CoCreateInstance(&MSDAINITIALIZE, None, CLSCTX_INPROC_SERVER)?;
            let mut source: Option<IUnknown> = None;
            init.GetDataSource(
                None,
                CLSCTX_INPROC_SERVER.0,
                &HSTRING::from(connection),
                &IDBInitialize::IID,
                &mut source,
            )?;
            let database: IDBInitialize = source.ok_or(windows::core::Error::from(E_FAIL))?.cast()?;
            database.Initialize()?;
            let session: IDBCreateCommand = database
                .cast::<IDBCreateSession>()?
                .CreateSession(None, &IDBCreateCommand::IID)?
                .cast()?;
            let command: ICommandText = session.CreateCommand(None, &ICommandText::IID)?.cast()?;
            Ok(Index { command })
        }
    }

    unsafe fn query(&self, sql: &str) -> Result<Vec<Row>> {
        unsafe {
            self.command.SetCommandText(&DBGUID_DEFAULT, &HSTRING::from(sql))?;
            let mut unknown: Option<IUnknown> = None;
            self.command
                .Execute(None, &IRowset::IID, None, None, Some(&mut unknown))?;
            let rowset: IRowset = unknown.ok_or(windows::core::Error::from(E_FAIL))?.cast()?;
            let accessor: IAccessor = rowset.cast()?;

            let binding = |ordinal: usize, column: usize| DBBINDING {
                iOrdinal: ordinal,
                obValue: column + std::mem::offset_of!(Column, value),
                obLength: column + std::mem::offset_of!(Column, length),
                obStatus: column + std::mem::offset_of!(Column, status),
                dwPart: (DBPART_VALUE.0 | DBPART_LENGTH.0 | DBPART_STATUS.0) as u32,
                dwMemOwner: DBMEMOWNER_CLIENTOWNED.0 as u32,
                eParamIO: DBPARAMIO_NOTPARAM.0 as u32,
                cbMaxLen: MAX_CHARS * 2,
                wType: DBTYPE_WSTR.0 as u16,
                ..Default::default()
            };
            let bindings = [
                binding(1, std::mem::offset_of!(RowBuffer, path)),
                binding(2, std::mem::offset_of!(RowBuffer, name)),
                binding(3, std::mem::offset_of!(RowBuffer, item_type)),
            ];
            let mut handle = HACCESSOR::default();
            accessor.CreateAccessor(
                DBACCESSOR_ROWDATA.0 as u32,
                bindings.len(),
                bindings.as_ptr(),
                size_of::<RowBuffer>(),
                &mut handle,
                None,
            )?;

            let mut buffer: Box<RowBuffer> = Box::new(std::mem::zeroed());
            let mut rows = Vec::new();
            loop {
                // GetNextRows takes HROW**: the first slot points at the handle buffer,
                // and the slice length is the number of rows requested.
                let mut handles = [0usize; 32];
                let mut slots = [std::ptr::null_mut::<usize>(); 32];
                slots[0] = handles.as_mut_ptr();
                let mut fetched = 0usize;
                let _ = rowset.GetNextRows(0, 0, &mut fetched, &mut slots);
                if fetched == 0 {
                    break;
                }
                for &row in &handles[..fetched] {
                    if rowset
                        .GetData(row, handle, (&mut *buffer as *mut RowBuffer).cast())
                        .is_ok()
                    {
                        // A truncated URL could point at a different file. Do not
                        // convert missing, truncated or otherwise failed values.
                        let Some(path) = buffer.path.text().and_then(|url| item_url_to_path(&url)) else {
                            continue;
                        };
                        // A row without a name matches no query.
                        let Some(name) = buffer.name.text() else {
                            continue;
                        };
                        rows.push(Row {
                            name,
                            path,
                            is_folder: buffer.item_type.text().as_deref() == Some("Directory"),
                        });
                    }
                }
                let _ = rowset.ReleaseRows(
                    fetched,
                    handles.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
            }
            let _ = accessor.ReleaseAccessor(handle, None);
            Ok(rows)
        }
    }
}

/// Windows Search's compact `file:C:/...` form contains literal filename
/// characters (including `%20`), not URI escapes. Standard file URLs use UTF-8
/// percent escapes. Decode those once, without URL normalization or form-style
/// `+` decoding, and return the same absolute backslash paths as Everything.
fn item_url_to_path(url: &str) -> Option<String> {
    if !url.get(..5)?.eq_ignore_ascii_case("file:") {
        return None;
    }
    let rest = &url[5..];
    let (rest, escaped) = if let Some(local) = rest.strip_prefix("///") {
        (local, true)
    } else {
        (rest, rest.starts_with("//"))
    };
    if escaped && rest.contains(['?', '#']) {
        return None;
    }
    let mut bytes = Vec::with_capacity(rest.len());
    let mut input = rest.bytes();
    while let Some(byte) = input.next() {
        if escaped && byte == b'%' {
            let high = (input.next()? as char).to_digit(16)?;
            let low = (input.next()? as char).to_digit(16)?;
            let decoded = (high * 16 + low) as u8;
            // Escaped separators would change the path's structure.
            if matches!(decoded, b'/' | b'\\') {
                return None;
            }
            bytes.push(decoded);
        } else {
            bytes.push(byte);
        }
    }
    let path = String::from_utf8(bytes).ok()?.replace('/', "\\");
    let tail = if let Some(unc) = path.strip_prefix(r"\\") {
        let (server, tail) = unc.split_once('\\')?;
        if server.is_empty() || server.ends_with(['.', ' ']) || server.contains('@') {
            return None;
        }
        tail
    } else {
        let bytes = path.as_bytes();
        if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || &bytes[1..3] != b":\\" {
            return None;
        }
        &path[3..]
    };
    // Reject relative components, device paths, ADS, and invalid filename
    // characters rather than hand a different interpretation to the shell.
    if path
        .chars()
        .any(|c| c.is_control() || matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
        || path.strip_prefix(r"\\").unwrap_or(tail).contains(':')
        || tail.split('\\').any(|part| part.ends_with(['.', ' ']))
        || (path.starts_with(r"\\") && tail.split('\\').next()?.is_empty())
    {
        return None;
    }
    Some(path)
}

/// The query's words, without double quotes and wildcards, which would break
/// out of the index's `CONTAINS` literal and change Everything's search.
/// Apostrophes stay, so `it's` finds `it's.txt`; `sql` escapes them.
fn words(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(|word| word.replace(['"', '*', '?'], ""))
        .filter(|word| word.chars().any(|c| c != '\''))
        .collect()
}

/// Builds the index queries for file names, each newest first: words that
/// start a word in the name, then words inside the name that the first query
/// misses, such as `report` in `bug-reporting.txt`. A second query rather than
/// an `OR`, so newer matches inside names can't push the first ones out of the
/// `TOP` rows. Returns no queries if there are no words.
fn sql(words: &[String]) -> Vec<String> {
    if words.is_empty() {
        return Vec::new();
    }
    let prefix = words
        .iter()
        // Without apostrophes, which would end the CONTAINS literal.
        .map(|word| format!("CONTAINS(System.FileName, '\"{}*\"')", word.replace('\'', "")))
        .collect::<Vec<_>>()
        .join(" AND ");
    let inside = words
        .iter()
        // LIKE treats % _ [ as wildcards; brackets make them literal. A doubled
        // apostrophe is one apostrophe in the SQL string.
        .map(|word| {
            word.replace('[', "[[]")
                .replace('%', "[%]")
                .replace('_', "[_]")
                .replace('\'', "''")
        })
        .map(|word| format!("System.FileName LIKE '%{word}%'"))
        .collect::<Vec<_>>()
        .join(" AND ");
    let select = |filter: String| {
        format!(
            "SELECT TOP {CANDIDATES} System.ItemUrl, System.FileName, System.ItemType \
             FROM SystemIndex WHERE SCOPE='file:' AND {filter} ORDER BY System.DateModified DESC"
        )
    };
    vec![select(prefix.clone()), select(format!("{inside} AND NOT ({prefix})"))]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_urls_become_absolute_windows_paths() {
        for (url, expected) in [
            ("file:C:/Users/x/Documents/a.txt", r"C:\Users\x\Documents\a.txt"),
            ("file:C:/", r"C:\"),
            ("file:C:/Start Menu/a+b #1.txt", r"C:\Start Menu\a+b #1.txt"),
            ("file:C:/Users/Öffentlich/a.txt", r"C:\Users\Öffentlich\a.txt"),
            ("file:C:/literal%20%2520%3A.txt", r"C:\literal%20%2520%3A.txt"),
            ("file:C:/100%.txt", r"C:\100%.txt"),
            ("file:///C:/a%20b/%C3%96ffentlich.txt", r"C:\a b\Öffentlich.txt"),
            ("FILE:///c:/%2520%23+file.txt", r"c:\%20#+file.txt"),
            (r"file:///C:\Users\x\a.txt", r"C:\Users\x\a.txt"),
            ("file://server/share/a%20b.txt", r"\\server\share\a b.txt"),
            ("file://server/share/Öffentlich.txt", r"\\server\share\Öffentlich.txt"),
            (r"file:///\\server\share\a.txt", r"\\server\share\a.txt"),
            (r"file:\\server\share\a.txt", r"\\server\share\a.txt"),
        ] {
            assert_eq!(item_url_to_path(url).as_deref(), Some(expected), "{url}");
        }
    }

    #[test]
    fn malformed_item_urls_are_skipped() {
        for url in [
            "",
            "file",
            "https://server/a.txt",
            "mapi:message",
            "C:/a.txt",
            "file:",
            "file:relative.txt",
            "file:C:a.txt",
            "file:/a.txt",
            "file://server",
            "file://server/",
            "file:////server/share/a.txt",
            "file:///C:/bad%",
            "file:///C:/bad%2",
            "file:///C:/bad%GG",
            "file:///C:/bad%FF",
            "file:///C:/bad%00",
            "file:///C:/bad%0A",
            "file:///C:/bad%2Fname",
            "file:///C:/bad%5cname",
            "file:C:/bad\0name",
            "file:C:/a.txt:stream",
            "file:///C:/a.txt?query",
            "file:///C:/a.txt#fragment",
            "file:C:/a*b",
            "file:C:/a.txt.",
            "file:C:/folder /a.txt",
            "file:C:/../a.txt",
            "file://server/share/../a.txt",
            "file://./share/a.txt",
            "file://?/C:/a.txt",
            "file://user@server/share/a.txt",
        ] {
            assert_eq!(item_url_to_path(url), None, "{url:?}");
        }
    }

    #[test]
    fn columns_without_a_value_have_no_text() {
        // The buffer is reused, so a column the index skips still holds the last row's text.
        let mut column: Box<Column> = Box::new(unsafe { std::mem::zeroed() });
        column.value[..5].copy_from_slice(&crate::util::wide("a.txt"));
        column.length = 10;
        column.status = DBSTATUS_S_OK.0 as u32;
        assert_eq!(column.text().as_deref(), Some("a.txt"));
        for status in [DBSTATUS_S_ISNULL, DBSTATUS_S_TRUNCATED, DBSTATUS_E_UNAVAILABLE] {
            column.status = status.0 as u32;
            assert_eq!(column.text(), None);
        }
    }

    #[test]
    fn index_queries_select_real_item_urls() {
        for query in sql(&words("report")) {
            assert!(query.contains("System.ItemUrl, System.FileName, System.ItemType"));
        }
    }

    #[test]
    fn per_file_icons_are_programs_and_shortcuts_not_types() {
        assert!(is_per_file_icon(r"file:c:\tools\app.exe"));
        assert!(!is_per_file_icon("file:.pdf"));
        assert!(!is_per_file_icon("file:<folder>"));
        assert!(!is_per_file_icon("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"));
    }

    /// Queries the real Windows Search index through the worker thread.
    /// Needs the Windows Search service, so CI skips it:
    /// `cargo test -- --ignored searches_the_windows_index`
    #[test]
    #[ignore]
    fn searches_the_windows_index() {
        let (tx, rx) = channel();
        let search = FileSearch::spawn(HWND::default(), 0, tx, 32);
        let exclude: Arc<[String]> = Arc::from(crate::config::Config::default().file_search_exclude);
        for query in ["readme", "setup", "read me", "zzqx-no-such-file-qxzz"] {
            let started = Instant::now();
            let id = search.search(query, 5, exclude.clone(), false);
            let hits = loop {
                let mut results = rx
                    .recv_timeout(Duration::from_secs(10))
                    .expect("no results from the worker");
                if results.id == id
                    && let Some(hits) = results.hits.take()
                {
                    break hits;
                }
            };
            println!("{query}: {} hits in {:?}", hits.len(), started.elapsed());
            for hit in &hits {
                println!("  {} {}", if hit.is_folder { "dir " } else { "file" }, hit.path);
                assert!(
                    !is_excluded(&hit.path, &exclude),
                    "excluded path returned: {}",
                    hit.path
                );
            }
        }
    }

    /// Queries a running Everything, then ranks its rows as the worker does.
    /// Needs Everything, so CI skips it:
    /// `cargo test -- --ignored searches_with_everything`
    #[test]
    #[ignore]
    fn searches_with_everything() {
        let exclude: Arc<[String]> = Arc::from(crate::config::Config::default().file_search_exclude);
        let profile = std::env::var("USERPROFILE").unwrap().to_lowercase();
        let (replies, messages) = channel();
        let mut everything = None;
        let mut matcher = NameMatcher::new();
        for query in [
            "readme",
            "setup",
            "read me",
            "wisp",
            "everything.rs",
            "zzqx-no-such-file-qxzz",
        ] {
            let request = Query {
                id: 0,
                query: query.into(),
                limit: 5,
                exclude: exclude.clone(),
                everything: true,
            };
            let started = Instant::now();
            let Waited::Rows(rows) =
                ask_everything(&mut everything, &mut None, &replies, &messages, &request, &words(query))
            else {
                panic!("Everything is not running or did not answer");
            };
            let took = started.elapsed();
            let count = rows.len();
            for row in &rows {
                assert!(
                    !is_excluded(&row.path, &exclude),
                    "excluded path returned: {}",
                    row.path
                );
            }
            let hits = rank(&[rows], &request, &profile, &mut matcher);
            println!("{query}: {count} rows in {took:?}");
            for hit in &hits {
                println!("  {} {}", if hit.is_folder { "dir " } else { "file" }, hit.path);
            }
        }

        // A newer query stops the wait, and the late reply is dropped.
        let request = |query: &str| Query {
            id: 0,
            query: query.into(),
            limit: 5,
            exclude: exclude.clone(),
            everything: true,
        };
        replies
            .send(Message::Request(Request::Search(request("newer"))))
            .unwrap();
        let waited = ask_everything(
            &mut everything,
            &mut None,
            &replies,
            &messages,
            &request("setup"),
            &words("setup"),
        );
        assert!(matches!(waited, Waited::Newer(Request::Search(newer)) if newer.query == "newer"));
        std::thread::sleep(Duration::from_millis(300));
        assert!(messages.try_recv().is_err(), "a late reply got through");
        let Waited::Rows(rows) = ask_everything(
            &mut everything,
            &mut None,
            &replies,
            &messages,
            &request("wisp"),
            &words("wisp"),
        ) else {
            panic!("Everything stopped answering after a cancelled query");
        };
        assert!(!rows.is_empty());
    }

    #[test]
    fn sql_escapes_query_text() {
        let sql = |query: &str| sql(&words(query));
        assert!(sql("  ").is_empty());
        assert!(sql("'\"*").is_empty());
        let q = sql("it's \"x\" a*b");
        let prefix = "CONTAINS(System.FileName, '\"its*\"') AND CONTAINS(System.FileName, '\"x*\"') AND CONTAINS(System.FileName, '\"ab*\"')";
        assert!(q[0].contains(&format!("AND {prefix} ORDER BY")));
        assert!(q[1].contains(&format!(
            "System.FileName LIKE '%it''s%' AND System.FileName LIKE '%x%' AND System.FileName LIKE '%ab%' AND NOT ({prefix})"
        )));
        let q = sql("50%_[a]");
        assert!(q[1].contains("System.FileName LIKE '%50[%][_][[]a]%'"));
    }

    #[test]
    fn ranks_word_starts_above_matches_inside_names() {
        let row = |name: &str| Row {
            name: name.into(),
            path: format!(r"C:\Users\me\Downloads\{name}"),
            is_folder: false,
        };
        let request = Query {
            id: 0,
            query: "setup".into(),
            limit: 5,
            exclude: Arc::from(Vec::new()),
            everything: false,
        };
        // Both are the newest row of their query; the word start wins.
        let passes = vec![vec![row("setup.exe")], vec![row("rsetup.exe")]];
        let hits = rank(&passes, &request, r"c:\users\me", &mut NameMatcher::new());
        let names: Vec<&str> = hits.iter().map(|hit| hit.name.as_str()).collect();
        assert_eq!(names, ["setup.exe", "rsetup.exe"]);
        assert_eq!(hits[1].highlights, vec![(1, 5)]);

        // The limit keeps the best hits, and equal scores stay newest first.
        let passes = vec![vec![row("rsetup.exe"), row("setup.exe"), row("setup.msi")]];
        let request = Query { limit: 2, ..request };
        let hits = rank(&passes, &request, r"c:\users\me", &mut NameMatcher::new());
        let names: Vec<&str> = hits.iter().map(|hit| hit.name.as_str()).collect();
        assert_eq!(names, ["setup.exe", "setup.msi"]);
        assert_eq!(hits[0].icon_key, r"file:c:\users\me\downloads\setup.exe");
    }

    #[test]
    fn late_hits_fill_spare_slots_without_moving_visible_rows() {
        let hit = |path: &str| FileHit {
            name: path.into(),
            path: path.into(),
            is_folder: false,
            highlights: Vec::new(),
            icon_key: String::new(),
        };
        let mut shown = vec![hit(r"C:\Report.docx"), hit(r"C:\Report.pdf")];
        append_hits(
            &mut shown,
            vec![
                hit(r"c:\report.docx"),
                hit(r"C:\AnnualReport.docx"),
                hit(r"C:\OldReport.pdf"),
            ],
            3,
        );
        let paths: Vec<_> = shown.iter().map(|hit| hit.path.as_str()).collect();
        assert_eq!(paths, [r"C:\Report.docx", r"C:\Report.pdf", r"C:\AnnualReport.docx"]);
    }

    #[test]
    fn a_cancel_supersedes_any_queued_file_query() {
        let (send, messages) = channel();
        let query = |id| {
            Request::Search(Query {
                id,
                query: "report".into(),
                limit: 5,
                exclude: Arc::from([]),
                everything: false,
            })
        };
        send.send(Message::Request(query(1))).unwrap();
        send.send(Message::Request(Request::Cancel)).unwrap();
        assert!(matches!(newer(&messages), Ok(Some(Request::Cancel))));
        send.send(Message::Request(Request::Cancel)).unwrap();
        send.send(Message::Request(query(3))).unwrap();
        assert!(matches!(
            newer(&messages),
            Ok(Some(Request::Search(Query { id: 3, .. })))
        ));
    }

    #[test]
    fn excludes_noise_folders() {
        let exclude: Vec<String> = vec!["node_modules".into(), "AppData".into()];
        assert!(is_excluded(r"C:\Users\me\code\app\node_modules\x\README.md", &exclude));
        assert!(is_excluded(r"C:\Users\me\appdata\Local\x.txt", &exclude));
        assert!(is_excluded(r"C:\Users\me\.git\config", &exclude));
        assert!(is_excluded(r"C:\Users\me\.claude.json.backup", &exclude));
        assert!(!is_excluded(r"C:\Users\me\Documents\resume.pdf", &exclude));
    }

    #[test]
    fn locates_user_folders() {
        let profile = r"c:\users\me";
        assert_eq!(location(r"C:\Users\me\Downloads\a.pdf", profile), (true, 1));
        assert_eq!(location(r"C:\Users\me\OneDrive - Work\Docs\a.pdf", profile), (true, 2));
        assert_eq!(location(r"C:\Users\me\code\proj\src\a.rs", profile), (false, 3));
    }

    #[test]
    fn ranks_user_files_above_deep_matches() {
        let rows = vec![
            Row {
                name: "resume.txt".into(),
                path: r"C:\Users\me\code\a\b\c\d\resume.txt".into(),
                is_folder: false,
            },
            Row {
                name: "Resume.pdf".into(),
                path: r"C:\Users\me\Downloads\Resume.pdf".into(),
                is_folder: false,
            },
        ];
        let request = Query {
            id: 0,
            query: "resume".into(),
            limit: 5,
            exclude: Arc::from(Vec::new()),
            everything: false,
        };
        let hits = rank(&[rows], &request, r"c:\users\me", &mut NameMatcher::new());
        assert_eq!(hits[0].path, r"C:\Users\me\Downloads\Resume.pdf");
        assert_eq!(hits[0].highlights, vec![(0, 6)]);
        assert_eq!(hits[0].icon_key, "file:.pdf");
    }
}
