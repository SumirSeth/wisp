use super::{
    Bitmap, Id, Mailbox, Revision, SectionKey, TileRevision, TileView, Update, View, manifest,
    settings::{self, Setting, Values},
    transport::{Process, Stop},
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::num::NonZeroI16;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicU64, Ordering},
    mpsc::{self, Receiver, SyncSender},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use wisp_plugin_api::lifecycle::{Host, HostEvent};
use wisp_plugin_api::{self as api, Message};

const STARTUP: Duration = Duration::from_secs(5);
const REQUEST: Duration = Duration::from_secs(2);
const STABLE: Duration = Duration::from_secs(60);
const QUEUE: usize = api::MAX_ICONS + api::MAX_SECTIONS + 8;
/// Most result messages, and rows, one plugin may send for one query.
const MAX_LAUNCHER_MESSAGES: usize = 4;
const MAX_LAUNCHER_ITEMS: usize = 32;
static GENERATION: AtomicU64 = AtomicU64::new(1);
// A message is about as large as a frame, and debug builds keep several copies on
// the stack. Windows commits stack pages only as they are touched.
const STACK: usize = 8 << 20;

#[cfg(test)]
mod windows_tests;

#[allow(clippy::large_enum_variant)] // There are only QUEUE preallocated message slots.
enum Event {
    Stop,
    ContextChanged,
    Activate(Revision, u16),
    Interact(Revision, Interaction),
    NotificationActivate(u64, u16),
    Clock(u64, api::ClockInput),
    Received(u64, Message),
    Disconnected(u64),
    // --- Now tiles ---
    TileActivate(TileRevision, u16),
}

#[derive(Clone, Copy)]
enum Interaction {
    Menu(u16),
    Scroll { part: u8, action: u16, notches: NonZeroI16 },
}

impl Interaction {
    fn available(self, view: &api::DockView) -> bool {
        match self {
            Self::Menu(action) => view
                .menu
                .iter()
                .any(|item| item.action() == Some(api::Action::Plugin(action))),
            Self::Scroll { part, action, .. } => view.scroll_at(usize::from(part)) == Some(action),
        }
    }
}

pub(super) struct Worker {
    pub mailbox: Arc<Mailbox>,
    pub views: BTreeMap<SectionKey, View>,
    pub attention: BTreeSet<SectionKey>,
    pub icons: BTreeMap<u16, Arc<Bitmap>>,
    pub keys: Box<[SectionKey]>,
    /// Resolved targets from the manifest's `[[open]]` list, by index.
    pub open: Vec<String>,
    pub clock: Option<(u64, api::ClockFace)>,
    // --- Now tiles ---
    pub tiles: BTreeMap<api::TileIndex, TileView>,
    control: Arc<Control>,
    thread: Option<JoinHandle<()>>,
}

struct Control {
    events: SyncSender<Event>,
    stopping: Stop,
    shortcut: Mutex<Option<u8>>,
    launcher: Mutex<LauncherWork>,
    settings: Mutex<Option<Values>>,
    environment: Mutex<Option<api::Environment>>,
}

impl Control {
    fn queue_shortcut(&self, shortcut: u8) {
        *self.shortcut.lock().unwrap() = Some(shortcut);
        let _ = self.events.try_send(Event::ContextChanged);
    }

    fn take_shortcut(&self) -> Option<u8> {
        self.shortcut.lock().unwrap().take()
    }

    fn stop(&self) {
        self.stopping.set();
        let _ = self.events.try_send(Event::Stop);
    }

    /// Keeps only the newest query, so a burst of keystrokes or a full event
    /// queue can never leave the companion answering an older one.
    fn query(&self, id: api::Number, text: api::QueryText) {
        let mut work = self.launcher.lock().unwrap();
        if work.query.as_ref().is_none_or(|query| id > query.id) {
            work.query = Some(LauncherQuery {
                id,
                text,
                asked: Instant::now(),
                delivered: false,
            });
        }
        drop(work);
        let _ = self.events.try_send(Event::ContextChanged);
    }

    /// The query to send to a companion that has been sent `sent` so far,
    /// and whose launcher is on `current`. A queued open of the current query
    /// goes first, or the newer query would leave it nothing to open.
    fn query_after(
        &self,
        sent: Option<api::Number>,
        current: Option<api::Number>,
    ) -> Option<(api::Number, api::QueryText)> {
        let mut work = self.launcher.lock().unwrap();
        if current.is_some() && work.open.is_some_and(|(id, _)| Some(id) == current) {
            return None;
        }
        let query = work.query.as_mut()?;
        // Only a query an earlier companion already had goes stale; one still
        // waiting for its first companion is sent however long startup took.
        if sent.is_some_and(|sent| query.id <= sent) || (query.delivered && query.asked.elapsed() >= QUERY_REPLAY) {
            return None;
        }
        query.delivered = true;
        Some((query.id, query.text.clone()))
    }

    /// Forgets a query a companion had when it died. It may be what killed
    /// it, and replaying it would crash the restarted companion the same way.
    fn drop_delivered_query(&self) {
        let mut work = self.launcher.lock().unwrap();
        if work.query.as_ref().is_some_and(|query| query.delivered) {
            work.query = None;
        }
    }

    /// Waits for any outstanding request instead of being dropped by it.
    fn open_result(&self, id: api::Number, action: u16) {
        self.launcher.lock().unwrap().open = Some((id, action));
        let _ = self.events.try_send(Event::ContextChanged);
    }

    /// Takes the queued open once `current` is its query. An open of an older
    /// query than the companion's current one can no longer be honoured.
    fn take_open(&self, current: Option<api::Number>) -> Option<(api::Number, u16)> {
        let current = current?;
        let mut work = self.launcher.lock().unwrap();
        match work.open {
            Some((id, _)) if id == current => work.open.take(),
            Some((id, _)) if id < current => {
                work.open = None;
                None
            }
            _ => None,
        }
    }
}

/// Launcher requests waiting for the companion.
#[derive(Default)]
struct LauncherWork {
    /// The newest query. Kept across restarts, so a companion that starts or
    /// restarts during a search still answers it.
    query: Option<LauncherQuery>,
    /// The newest result to open, sent once no other request is outstanding.
    open: Option<(api::Number, u16)>,
}

struct LauncherQuery {
    id: api::Number,
    text: api::QueryText,
    asked: Instant,
    /// Sent to some companion already, so a replay may go stale.
    delivered: bool,
}

/// A restarted companion is not asked a query older than this.
const QUERY_REPLAY: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Workers {
    active: BTreeMap<PathBuf, Vec<Arc<Control>>>,
    removing: BTreeSet<PathBuf>,
}

static WORKERS: Mutex<Workers> = Mutex::new(Workers {
    active: BTreeMap::new(),
    removing: BTreeSet::new(),
});
static WORKER_EXIT: Condvar = Condvar::new();

/// Lives on the supervisor thread until its process and pipe have closed.
struct Registration<'a> {
    package: PathBuf,
    control: &'a Arc<Control>,
}

impl<'a> Registration<'a> {
    fn new(package: PathBuf, control: &'a Arc<Control>) -> Option<Self> {
        let mut workers = WORKERS.lock().unwrap();
        if workers.removing.contains(&package) {
            return None;
        }
        workers.active.entry(package.clone()).or_default().push(control.clone());
        Some(Self { package, control })
    }
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        let mut workers = WORKERS.lock().unwrap();
        if let std::collections::btree_map::Entry::Occupied(mut entry) = workers.active.entry(self.package.clone()) {
            let active = entry.get_mut();
            active.retain(|control| !Arc::ptr_eq(control, self.control));
            if active.is_empty() {
                entry.remove();
            }
        }
        WORKER_EXIT.notify_all();
    }
}

struct Removal<'a>(&'a Path);

impl Drop for Removal<'_> {
    fn drop(&mut self) {
        WORKERS.lock().unwrap().removing.remove(self.0);
    }
}

/// Reserves the package against new supervisors for the duration of deletion.
/// The caller only waits for workers that belong to this on-disk package.
pub(super) fn remove_with_worker_stopped(
    package: &Path,
    remove: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let removal = {
        let mut workers = WORKERS.lock().unwrap();
        if !workers.removing.insert(package.to_owned()) {
            return Err("This plugin is already being removed.".into());
        }
        for control in workers.active.get(package).into_iter().flatten() {
            control.stop();
        }
        Removal(package)
    };
    let workers = WORKERS.lock().unwrap();
    let (workers, _) = WORKER_EXIT
        .wait_timeout_while(workers, Duration::from_secs(4), |workers| {
            workers.active.contains_key(package)
        })
        .unwrap();
    let stopped = !workers.active.contains_key(package);
    drop(workers);
    let result = if stopped {
        remove()
    } else {
        Err("The plugin process did not stop in time.".into())
    };
    drop(removal);
    result
}

impl Worker {
    pub fn start(
        hwnd: HWND,
        data: &Path,
        id: Id,
        settings: Option<Values>,
        environment: Option<api::Environment>,
    ) -> Option<Self> {
        Self::start_with(hwnd, data, id, settings, environment, Duration::from_secs(1))
    }

    fn start_with(
        hwnd: HWND,
        data: &Path,
        id: Id,
        settings: Option<Values>,
        environment: Option<api::Environment>,
        retry: Duration,
    ) -> Option<Self> {
        let mailbox = Arc::new(Mailbox::new(hwnd));
        // Read once for the host's action lookup. The supervising thread reads
        // the manifest again for its own validation.
        let open = manifest::package(data, id)
            .map(|package| package.open.into_iter().map(|app| app.target).collect())
            .unwrap_or_default();
        let stopping = Stop::new().ok()?;
        let (events, receiver) = mpsc::sync_channel(QUEUE);
        let control = Arc::new(Control {
            events,
            stopping,
            shortcut: Mutex::default(),
            launcher: Mutex::default(),
            settings: Mutex::new(settings),
            environment: Mutex::new(environment),
        });
        let thread = {
            let mailbox = mailbox.clone();
            let control = control.clone();
            let data = data.to_owned();
            thread::Builder::new()
                .name(format!("plugin {}", id.as_str()))
                .stack_size(STACK)
                .spawn(move || {
                    #[cfg(test)]
                    let _thread = windows_tests::PluginThread::start();
                    let mut registration = None;
                    let mut run = || {
                        let root = manifest::plugins_dir(&data)?;
                        registration = Registration::new(root.join(id.as_str()), &control);
                        if registration.is_some() {
                            let package = manifest::executable(&root, id)?;
                            let keys: Box<[_]> = package
                                .sections
                                .iter()
                                .map(|section| SectionKey::new(id, &section.id).expect("validated section ID"))
                                .collect();
                            mailbox.sections(keys);
                            mailbox.set_name(&package.name);
                            supervise(&data, id, &mailbox, &control, &receiver, &package, retry);
                        }
                        Ok::<(), String>(())
                    };
                    if let Err(error) = run() {
                        mailbox.fail(io::ErrorKind::InvalidData);
                        mailbox.sections(Box::default());
                        eprintln!("Plugin {}: {error}", id.as_str());
                    }
                    // A package edit can request a restart as soon as the
                    // registration drops. Publish completion before waking it.
                    mailbox.finish();
                    drop(registration);
                })
                .ok()?
        };
        Some(Self {
            mailbox,
            views: BTreeMap::new(),
            attention: BTreeSet::new(),
            icons: BTreeMap::new(),
            keys: Box::default(),
            open,
            clock: None,
            tiles: BTreeMap::new(),
            control,
            thread: Some(thread),
        })
    }

    pub fn clock_activate(&self, generation: u64, input: api::ClockInput) {
        let _ = self.control.events.try_send(Event::Clock(generation, input));
    }

    pub fn update_settings(&self, settings: Option<&Values>) {
        let mut current = self.control.settings.lock().unwrap();
        if current.as_ref() != settings {
            *current = settings.cloned();
            // An already queued event also wakes the connection when the queue is full.
            let _ = self.control.events.try_send(Event::ContextChanged);
        }
    }

    pub fn update_environment(&self, environment: &api::Environment) {
        let mut current = self.control.environment.lock().unwrap();
        if current.as_ref() != Some(environment) {
            *current = Some(environment.clone());
            let _ = self.control.events.try_send(Event::ContextChanged);
        }
    }

    pub fn activate(&self, revision: Revision, action: u16) {
        let _ = self.control.events.try_send(Event::Activate(revision, action));
    }

    pub fn tile_activate(&self, revision: TileRevision, action: u16) {
        let _ = self.control.events.try_send(Event::TileActivate(revision, action));
    }

    pub fn notification_activate(&self, generation: u64, action: u16) {
        let _ = self
            .control
            .events
            .try_send(Event::NotificationActivate(generation, action));
    }

    pub fn menu(&self, revision: Revision, action: u16) {
        let _ = self
            .control
            .events
            .try_send(Event::Interact(revision, Interaction::Menu(action)));
    }

    pub fn scroll(&self, revision: Revision, part: u8, action: u16, notches: NonZeroI16) {
        let _ = self
            .control
            .events
            .try_send(Event::Interact(revision, Interaction::Scroll { part, action, notches }));
    }

    pub fn shortcut(&self, shortcut: u8) {
        self.control.queue_shortcut(shortcut);
    }

    pub fn query(&self, id: api::Number, text: api::QueryText) {
        self.control.query(id, text);
    }

    pub fn open_result(&self, id: api::Number, action: u16) {
        self.control.open_result(id, action);
    }

    pub fn finished(&self) -> bool {
        self.mailbox.finished() || self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub(super) fn stop(&self) {
        self.mailbox.close();
        self.control.stop();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.mailbox.abandon();
        self.stop();
    }
}

fn receive(input: &Receiver<Event>, stopping: impl Fn() -> bool, deadline: Option<Instant>) -> io::Result<Event> {
    let closed = || io::Error::from(io::ErrorKind::Interrupted);
    if stopping() {
        return Err(closed());
    }
    let event = match deadline {
        Some(deadline) => {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            input.recv_timeout(remaining).map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => io::ErrorKind::TimedOut.into(),
                mpsc::RecvTimeoutError::Disconnected => closed(),
            })
        }
        None => input.recv().map_err(|_| closed()),
    }?;
    if matches!(event, Event::Stop) || stopping() {
        return Err(closed());
    }
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(event)
}

fn supervise(
    data: &Path,
    id: Id,
    mailbox: &Mailbox,
    control: &Control,
    input: &Receiver<Event>,
    package: &manifest::Executable,
    retry: Duration,
) {
    let mut delay = retry;
    loop {
        let Ok(epoch) = GENERATION.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1)) else {
            return;
        };
        if control.stopping.is_set() {
            return;
        }
        let started = Instant::now();
        mailbox.starting();
        if let Err(error) = run(data, id, mailbox, control, input, package, epoch)
            && !control.stopping.is_set()
        {
            mailbox.fail(error.kind());
            eprintln!("Plugin {}: {error}", id.as_str());
        }
        mailbox.publish(Update::Clear);
        if started.elapsed() >= STABLE {
            delay = retry;
        }
        let until = Instant::now() + delay;
        loop {
            match receive(input, || control.stopping.is_set(), Some(until)) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::TimedOut => break,
                Err(_) => return,
            }
        }
        delay = (delay * 2).min(Duration::from_secs(60));
    }
}

fn run(
    data: &Path,
    id: Id,
    mailbox: &Mailbox,
    control: &Control,
    input: &Receiver<Event>,
    package: &manifest::Executable,
    epoch: u64,
) -> io::Result<()> {
    let started = Instant::now();
    super::store::clear_removed_data(data, id).map_err(io::Error::other)?;
    let data = manifest::create_plugin_data(data, id).map_err(io::Error::other)?;
    let deadline = started + STARTUP;
    if Instant::now() >= deadline {
        return Err(io::ErrorKind::TimedOut.into());
    }
    let (process, pipe) = Process::start(&package.path, &data, deadline, &control.stopping)?;
    if control.stopping.is_set() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let failure = Arc::new(Mutex::new(None));
    let reader = {
        let mut pipe = pipe.clone();
        let events = control.events.clone();
        let failure = failure.clone();
        thread::Builder::new()
            .name("plugin pipe reader".into())
            .stack_size(STACK)
            .spawn(move || {
                #[cfg(test)]
                let _thread = windows_tests::PluginThread::start();
                // Room for a full launcher answer to every query while a key repeats.
                let mut budget = FrameBudget::new(64.0, 256.0);
                let error = loop {
                    match super::read_message(&mut pipe, || budget.charge("too many plugin frames")) {
                        Ok(message) => match events.try_send(Event::Received(epoch, message)) {
                            Ok(()) => {}
                            Err(mpsc::TrySendError::Full(_)) => {
                                break io::Error::new(io::ErrorKind::InvalidData, "plugin event queue is full");
                            }
                            Err(mpsc::TrySendError::Disconnected(_)) => return,
                        },
                        Err(error) => break error,
                    }
                };
                *failure.lock().unwrap() = Some(error);
                let _ = events.try_send(Event::Disconnected(epoch));
            })?
    };
    let connection = Connection {
        mailbox,
        input,
        control,
        settings: &package.settings,
        section_count: package.sections.len(),
        shortcut_count: package.shortcuts.len(),
        tile_count: package.tiles.len(),
        clock_declared: package.clock,
        expects_view: package.expects_view,
        failure: &failure,
        epoch,
    };
    let result = connection.exchange_with(id, started, STARTUP, |message, deadline| {
        super::write_message(message, pipe.writer(deadline))
    });
    if result.is_err() {
        control.drop_delivered_query();
    }
    pipe.stop();
    drop(process);
    let _ = reader.join();
    result
}

struct Connection<'a> {
    mailbox: &'a Mailbox,
    input: &'a Receiver<Event>,
    control: &'a Control,
    settings: &'a [Setting],
    section_count: usize,
    shortcut_count: usize,
    tile_count: usize,
    clock_declared: bool,
    expects_view: bool,
    failure: &'a Mutex<Option<io::Error>>,
    epoch: u64,
}

struct FrameBudget {
    available: f32,
    burst: f32,
    per_second: f32,
    last: Instant,
}

impl FrameBudget {
    fn new(burst: f32, per_second: f32) -> Self {
        Self {
            available: burst,
            burst,
            per_second,
            last: Instant::now(),
        }
    }

    fn charge(&mut self, error: &'static str) -> io::Result<()> {
        let now = Instant::now();
        self.available =
            (self.available + now.duration_since(self.last).as_secs_f32() * self.per_second).min(self.burst) - 1.0;
        self.last = now;
        if self.available < 0.0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, error));
        }
        Ok(())
    }
}

impl Connection<'_> {
    #[cfg(test)]
    fn exchange(&self, id: Id, started: Instant, startup: Duration, mut output: impl io::Write) -> io::Result<()> {
        self.exchange_with(id, started, startup, |message, _| {
            super::write_message(message, &mut output)
        })
    }

    fn exchange_with(
        &self,
        id: Id,
        started: Instant,
        startup: Duration,
        mut output: impl FnMut(&Message, Option<Instant>) -> io::Result<()>,
    ) -> io::Result<()> {
        let tick = || started.elapsed().as_millis().try_into().unwrap_or(u64::MAX);
        let deadline = |host: &Host| host.deadline().map(|until| started + Duration::from_millis(until));
        let mut send = |host: &Host, message: &Message| output(message, deadline(host));
        let mut host = Host::starting(self.epoch, startup.as_millis() as u64, self.expects_view);
        let result = (|| {
            let init = host.connected(tick(), id).map_err(io::Error::other)?;
            send(&host, &init)?;
            let mut latest: BTreeMap<api::Section, (Revision, api::DockView)> = BTreeMap::new();
            let mut icons = BTreeSet::new();
            let mut interactions: VecDeque<(Revision, Interaction)> = VecDeque::new();
            let mut clock_inputs = VecDeque::new();
            let mut initialized = false;
            let mut environment_sent = None;
            let mut checked = None;
            let mut sent = None;
            // Keep normal section updates bounded separately from one-time icon registrations.
            let mut budget = FrameBudget::new(16.0, 32.0);
            let mut sent_query = None;
            let mut launcher_messages = 0_usize;
            let mut launcher_items = 0_usize;
            let mut launcher_done = false;
            loop {
                if let Some(error) = self.failure.lock().unwrap().take() {
                    return Err(error);
                }
                if initialized {
                    let current = self.control.environment.lock().unwrap().clone();
                    if current != environment_sent {
                        if let Some(environment) = &current {
                            send(&host, &Message::V01(api::Route::Environment(environment.clone())))?;
                        }
                        environment_sent = current;
                    }
                }
                if initialized && !self.settings.is_empty() {
                    let saved = self.control.settings.lock().unwrap();
                    if checked.as_ref() != Some(&*saved) {
                        let message = settings::snapshot(self.settings, saved.as_ref())
                            .map(|snapshot| Message::V01(api::Route::Settings(snapshot)));
                        checked = Some(saved.clone());
                        drop(saved);
                        if message != sent
                            && let Some(message) = &message
                        {
                            send(&host, message)?;
                        }
                        sent = message;
                    }
                }
                if host.deadline().is_none()
                    && let Some(shortcut) = self.control.take_shortcut()
                    && usize::from(shortcut) < self.shortcut_count
                {
                    let now = tick();
                    let until = now.saturating_add(REQUEST.as_millis() as u64);
                    if let Some(message) = host.shortcut(shortcut, now, until).map_err(io::Error::other)? {
                        send(&host, &message)?;
                    }
                }
                // Serialized like clicks, but keep rapid wheel input and a menu
                // selection while a previous request is awaiting its reply.
                if host.deadline().is_none() {
                    while let Some((observed, interaction)) = interactions.pop_front() {
                        let Some((revision, body)) = latest.get(&observed.section) else {
                            continue;
                        };
                        if observed.generation != revision.generation || !interaction.available(body) {
                            continue;
                        }
                        let now = tick();
                        let until = now.saturating_add(REQUEST.as_millis() as u64);
                        let message = match interaction {
                            Interaction::Menu(action) => host.activate(*revision, action, now, until),
                            Interaction::Scroll { action, notches, .. } => {
                                host.scroll(*revision, action, notches, now, until)
                            }
                        };
                        if let Some(message) = message.map_err(io::Error::other)? {
                            send(&host, &message)?;
                            break;
                        }
                    }
                }
                if host.deadline().is_none()
                    && let Some(input) = clock_inputs.pop_front()
                {
                    let now = tick();
                    let until = now.saturating_add(REQUEST.as_millis() as u64);
                    if let Some(message) = host.clock_activate(input, now, until).map_err(io::Error::other)? {
                        send(&host, &message)?;
                    }
                }
                if host.ready()
                    && let Some((id, text)) = self.control.query_after(sent_query, host.launcher())
                {
                    sent_query = Some(id);
                    if let Some(message) = host.query(id, text).map_err(io::Error::other)? {
                        send(&host, &message)?;
                        launcher_messages = 0;
                        launcher_items = 0;
                        launcher_done = false;
                    }
                }
                // After the query, so a result of the query just sent can open.
                if host.ready()
                    && host.deadline().is_none()
                    && let Some((id, action)) = self.control.take_open(host.launcher())
                {
                    let now = tick();
                    let until = now.saturating_add(REQUEST.as_millis() as u64);
                    if let Some(message) = host.open_result(id, action, now, until).map_err(io::Error::other)? {
                        send(&host, &message)?;
                    }
                }
                match receive(self.input, || self.control.stopping.is_set(), deadline(&host))? {
                    Event::Disconnected(epoch) if epoch == self.epoch => {
                        return Err(self
                            .failure
                            .lock()
                            .unwrap()
                            .take()
                            .unwrap_or_else(|| io::ErrorKind::BrokenPipe.into()));
                    }
                    Event::Received(epoch, message) if epoch == self.epoch => {
                        // Launcher results have no lifecycle reply of their own.
                        // Only the newest query's results count; older ones drop.
                        let message = match message {
                            Message::V01(api::Route::Results { id, done, items }) => {
                                if host.launcher() == Some(id) && !launcher_done {
                                    launcher_messages += 1;
                                    launcher_items += items.len();
                                    if launcher_messages > MAX_LAUNCHER_MESSAGES || launcher_items > MAX_LAUNCHER_ITEMS
                                    {
                                        return Err(io::Error::new(
                                            io::ErrorKind::InvalidData,
                                            "too many launcher results",
                                        ));
                                    }
                                    self.mailbox.launcher(self.epoch, id, done, &items);
                                    launcher_done = done;
                                }
                                continue;
                            }
                            message => message,
                        };
                        let event = host.received(epoch, tick(), message).map_err(io::Error::other)?;
                        if matches!(
                            event,
                            HostEvent::View(..) | HostEvent::Attention(..) | HostEvent::Tile(..) | HostEvent::Clock(..)
                        ) {
                            budget.charge("too many plugin updates")?;
                        }
                        match event {
                            HostEvent::View(revision, view) => {
                                if revision.section.index() >= self.section_count {
                                    return Err(io::Error::new(io::ErrorKind::InvalidData, "undeclared dock section"));
                                }
                                if let Some(body) = &view {
                                    latest.insert(revision.section, (revision, body.clone()));
                                } else {
                                    latest.remove(&revision.section);
                                }
                                self.mailbox.publish(Update::View(revision, view));
                            }
                            HostEvent::Attention(section, active) => {
                                self.mailbox.attention(section, active && latest.contains_key(&section))
                            }
                            HostEvent::RegisterIcon(id, image) => {
                                if icons.len() >= api::MAX_ICONS || !icons.insert(id) {
                                    return Err(io::Error::new(
                                        io::ErrorKind::InvalidData,
                                        "too many or duplicate icon registrations",
                                    ));
                                }
                                self.mailbox.icon(id, &image);
                            }
                            HostEvent::Clock(face) => {
                                if !self.clock_declared {
                                    return Err(io::Error::new(io::ErrorKind::InvalidData, "undeclared clock"));
                                }
                                self.mailbox.clock(self.epoch, face);
                            }
                            HostEvent::Initialized => {
                                initialized = true;
                                if host.ready() {
                                    self.mailbox.initialized_without_view();
                                }
                            }
                            HostEvent::Replied(_) => {}
                            // --- Now tiles and notifications ---
                            HostEvent::Tile(revision, view) => {
                                if revision.tile.index() >= self.tile_count {
                                    return Err(io::Error::new(io::ErrorKind::InvalidData, "undeclared Now tile"));
                                }
                                self.mailbox.tile(revision, view);
                            }
                            HostEvent::Notify { title, body, action } => {
                                self.mailbox.notice(self.epoch, title, body, action)
                            }
                        }
                    }
                    Event::Clock(epoch, input) if self.clock_declared && epoch == self.epoch => {
                        if clock_inputs.len() < QUEUE {
                            clock_inputs.push_back(input);
                        }
                    }
                    Event::Interact(revision, interaction) => {
                        if interactions.len() < QUEUE {
                            interactions.push_back((revision, interaction));
                        }
                    }
                    Event::Activate(revision, action)
                        if latest
                            .get(&revision.section)
                            .is_some_and(|(_, view)| view.has_action(api::Action::Plugin(action))) =>
                    {
                        let now = tick();
                        let until = now.saturating_add(REQUEST.as_millis() as u64);
                        if let Some(message) = host.activate(revision, action, now, until).map_err(io::Error::other)? {
                            send(&host, &message)?;
                        }
                    }
                    Event::NotificationActivate(epoch, action) if epoch == self.epoch => {
                        let now = tick();
                        let until = now.saturating_add(REQUEST.as_millis() as u64);
                        if let Some(message) = host
                            .notification_activate(action, now, until)
                            .map_err(io::Error::other)?
                        {
                            send(&host, &message)?;
                        }
                    }
                    Event::TileActivate(revision, action) => {
                        let now = tick();
                        let until = now.saturating_add(REQUEST.as_millis() as u64);
                        if let Some(message) = host
                            .tile_activate(revision, action, now, until)
                            .map_err(io::Error::other)?
                        {
                            send(&host, &message)?;
                        }
                    }
                    _ => {}
                }
            }
        })();
        host.close(tick());
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on_plugin_stack(test: fn()) {
        thread::Builder::new()
            .stack_size(STACK)
            .spawn(test)
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn newest_shortcut_waits_for_the_outstanding_reply() {
        on_plugin_stack(|| {
            let (events, input) = mpsc::sync_channel(QUEUE);
            let control = Control {
                events,
                stopping: Stop::new().unwrap(),
                environment: Mutex::default(),
                settings: Mutex::default(),
                shortcut: Mutex::default(),
                launcher: Mutex::default(),
            };
            let mailbox = Mailbox::new(HWND::default());
            let connection = Connection {
                mailbox: &mailbox,
                input: &input,
                control: &control,
                settings: &[],
                section_count: 1,
                shortcut_count: 3,
                tile_count: 0,
                clock_declared: false,
                expects_view: true,
                failure: &Mutex::new(None),
                epoch: 1,
            };
            let received = |route| control.events.send(Event::Received(1, Message::V01(route))).unwrap();
            received(api::Route::Initialized { id: api::Number::MIN });
            received(api::Route::DockView {
                section: api::Section::FIRST,
                revision: api::Number::MIN,
                view: None,
            });
            control.events.send(Event::NotificationActivate(1, 17)).unwrap();

            struct Output<'a> {
                control: &'a Control,
                shortcuts: Vec<u8>,
            }
            impl io::Write for Output<'_> {
                fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                    match api::decode(bytes).unwrap() {
                        Message::V01(api::Route::NotificationActivate { id, action: 17 }) => {
                            self.control.queue_shortcut(0);
                            self.control.queue_shortcut(2);
                            let reply = Message::V01(api::Route::NotificationActivated { id, accepted: true });
                            self.control.events.send(Event::Received(1, reply)).unwrap();
                        }
                        Message::V01(api::Route::Shortcut { shortcut, .. }) => {
                            self.shortcuts.push(shortcut);
                            self.control.events.send(Event::Disconnected(1)).unwrap();
                        }
                        Message::V01(api::Route::Initialize { .. }) => {}
                        _ => panic!("unexpected message"),
                    }
                    Ok(bytes.len())
                }

                fn flush(&mut self) -> io::Result<()> {
                    Ok(())
                }
            }
            let mut output = Output {
                control: &control,
                shortcuts: Vec::new(),
            };
            let error = connection
                .exchange(Id::parse("test@wisp").unwrap(), Instant::now(), STARTUP, &mut output)
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
            assert_eq!(output.shortcuts, [2]);
        });
    }

    #[test]
    fn launcher_work_keeps_the_newest_query_and_waits_to_open() {
        on_plugin_stack(|| {
            let (events, input) = mpsc::sync_channel(QUEUE);
            let control = Control {
                events,
                stopping: Stop::new().unwrap(),
                environment: Mutex::default(),
                settings: Mutex::default(),
                shortcut: Mutex::default(),
                launcher: Mutex::default(),
            };
            let mailbox = Mailbox::new(HWND::default());
            let connection = Connection {
                mailbox: &mailbox,
                input: &input,
                control: &control,
                settings: &[],
                section_count: 1,
                shortcut_count: 0,
                tile_count: 0,
                clock_declared: false,
                expects_view: true,
                failure: &Mutex::new(None),
                epoch: 1,
            };
            let received = |route| control.events.send(Event::Received(1, Message::V01(route))).unwrap();
            received(api::Route::Initialized { id: api::Number::MIN });
            received(api::Route::DockView {
                section: api::Section::FIRST,
                revision: api::Number::MIN,
                view: None,
            });
            control.events.send(Event::NotificationActivate(1, 17)).unwrap();
            // A burst far larger than the event queue, typed while starting.
            let text = api::QueryText::new("milk").unwrap();
            for id in 1..=60 {
                control.query(api::Number::new(id).unwrap(), text.clone());
            }
            let newest = api::Number::new(60).unwrap();

            struct Output<'a> {
                control: &'a Control,
                newest: api::Number,
                log: Vec<&'static str>,
                queries: Vec<api::Number>,
            }
            impl io::Write for Output<'_> {
                fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                    match api::decode(bytes).unwrap() {
                        Message::V01(api::Route::Query { id, .. }) => {
                            self.queries.push(id);
                            self.log.push("query");
                        }
                        Message::V01(api::Route::NotificationActivate { id, action: 17 }) => {
                            self.log.push("notice");
                            // Enter while the notification's reply is outstanding.
                            self.control.open_result(self.newest, 5);
                            let reply = Message::V01(api::Route::NotificationActivated { id, accepted: true });
                            self.control.events.send(Event::Received(1, reply)).unwrap();
                        }
                        Message::V01(api::Route::OpenResult { id, action: 5 }) => {
                            assert_eq!(id, self.newest);
                            self.log.push("open");
                            self.control.events.send(Event::Disconnected(1)).unwrap();
                        }
                        Message::V01(api::Route::Initialize { .. }) => {}
                        other => panic!("unexpected message {other:?}"),
                    }
                    Ok(bytes.len())
                }

                fn flush(&mut self) -> io::Result<()> {
                    Ok(())
                }
            }
            let mut output = Output {
                control: &control,
                newest,
                log: Vec::new(),
                queries: Vec::new(),
            };
            let error = connection
                .exchange(Id::parse("test@wisp").unwrap(), Instant::now(), STARTUP, &mut output)
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::BrokenPipe, "{:?}", output.log);
            assert_eq!(output.queries, [newest]);
            assert_eq!(output.log, ["query", "notice", "open"]);
            // A query the companion died with is never replayed: it may be
            // what killed it.
            control.drop_delivered_query();
            assert_eq!(control.query_after(None, None), None);
        });
    }

    #[test]
    fn a_launcher_only_companion_gets_queries_and_its_rows_reach_the_launcher() {
        on_plugin_stack(|| {
            let (events, input) = mpsc::sync_channel(QUEUE);
            let control = Control {
                events,
                stopping: Stop::new().unwrap(),
                environment: Mutex::default(),
                settings: Mutex::default(),
                shortcut: Mutex::default(),
                launcher: Mutex::default(),
            };
            let mailbox = Mailbox::new(HWND::default());
            let connection = Connection {
                mailbox: &mailbox,
                input: &input,
                control: &control,
                settings: &[],
                section_count: 1,
                shortcut_count: 0,
                tile_count: 0,
                clock_declared: false,
                expects_view: false,
                failure: &Mutex::new(None),
                epoch: 1,
            };
            // No dock section, tile or clock was declared, so the companion
            // only replies to the handshake and never publishes a view.
            control
                .events
                .send(Event::Received(
                    1,
                    Message::V01(api::Route::Initialized { id: api::Number::MIN }),
                ))
                .unwrap();
            let query = api::Number::new(7).unwrap();
            control.query(query, api::QueryText::new("milk").unwrap());

            struct Output<'a> {
                control: &'a Control,
                query: api::Number,
            }
            impl io::Write for Output<'_> {
                fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                    match api::decode(bytes).unwrap() {
                        Message::V01(api::Route::Query { id, .. }) => {
                            assert_eq!(id, self.query);
                            let mut items = api::LauncherItems::default();
                            items
                                .push(api::LauncherItem::new(api::Text::new("Milk").unwrap(), 1))
                                .unwrap();
                            self.control
                                .events
                                .send(Event::Received(
                                    1,
                                    Message::V01(api::Route::Results {
                                        id,
                                        done: true,
                                        items: items.clone(),
                                    }),
                                ))
                                .unwrap();
                            self.control
                                .events
                                .send(Event::Received(
                                    1,
                                    Message::V01(api::Route::Results { id, done: false, items }),
                                ))
                                .unwrap();
                            self.control.events.send(Event::Disconnected(1)).unwrap();
                        }
                        Message::V01(api::Route::Initialize { .. }) => {}
                        other => panic!("unexpected message {other:?}"),
                    }
                    Ok(bytes.len())
                }

                fn flush(&mut self) -> io::Result<()> {
                    Ok(())
                }
            }
            let mut output = Output {
                control: &control,
                query,
            };
            let error = connection
                .exchange(Id::parse("clip@wisp").unwrap(), Instant::now(), STARTUP, &mut output)
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
            let update = mailbox.take_updates().launcher.unwrap();
            assert_eq!((update.id, update.done), (query, true));
            assert_eq!(update.items.len(), 1);
            assert_eq!(update.items[0].title.as_str(), "Milk");
        });
    }

    #[test]
    fn a_restart_replaces_launcher_rows_even_when_its_clear_coalesces() {
        on_plugin_stack(|| {
            let (events, _input) = mpsc::sync_channel(QUEUE);
            let mailbox = Arc::new(Mailbox::new(HWND::default()));
            let id = Id::parse("notes@wisp").unwrap();
            let mut host = super::super::Host::default();
            host.workers.insert(
                id,
                Worker {
                    mailbox: mailbox.clone(),
                    views: BTreeMap::new(),
                    attention: BTreeSet::new(),
                    icons: BTreeMap::new(),
                    keys: Box::default(),
                    open: Vec::new(),
                    clock: None,
                    tiles: BTreeMap::new(),
                    control: Arc::new(Control {
                        events,
                        stopping: Stop::new().unwrap(),
                        settings: Mutex::default(),
                        environment: Mutex::default(),
                        shortcut: Mutex::default(),
                        launcher: Mutex::default(),
                    }),
                    thread: None,
                },
            );
            let query = api::Number::new(5).unwrap();
            let rows = |title| {
                let mut items = api::LauncherItems::default();
                items
                    .push(api::LauncherItem::new(api::Text::new(title).unwrap(), 1))
                    .unwrap();
                items
            };
            mailbox.launcher(1, query, false, &rows("old"));
            host.take_updates(HWND::default());
            // The companion restarts and the new one answers the replayed
            // query before the host drains the mailbox.
            mailbox.publish(Update::Clear);
            mailbox.launcher(2, query, true, &rows("new"));
            host.take_updates(HWND::default());
            let results = host.take_launcher_results();
            assert_eq!(results.len(), 1);
            let (_, update) = &results[0];
            assert_eq!((update.epoch, update.done), (2, true));
            assert_eq!(update.items.len(), 1);
            assert_eq!(update.items[0].title.as_str(), "new");
        });
    }

    #[test]
    fn a_queued_open_goes_before_a_newer_query() {
        on_plugin_stack(|| {
            let (events, input) = mpsc::sync_channel(QUEUE);
            let control = Control {
                events,
                stopping: Stop::new().unwrap(),
                environment: Mutex::default(),
                settings: Mutex::default(),
                shortcut: Mutex::default(),
                launcher: Mutex::default(),
            };
            let mailbox = Mailbox::new(HWND::default());
            let connection = Connection {
                mailbox: &mailbox,
                input: &input,
                control: &control,
                settings: &[],
                section_count: 1,
                shortcut_count: 0,
                tile_count: 0,
                clock_declared: false,
                expects_view: true,
                failure: &Mutex::new(None),
                epoch: 1,
            };
            let received = |route| control.events.send(Event::Received(1, Message::V01(route))).unwrap();
            received(api::Route::Initialized { id: api::Number::MIN });
            received(api::Route::DockView {
                section: api::Section::FIRST,
                revision: api::Number::MIN,
                view: None,
            });
            control.events.send(Event::NotificationActivate(1, 17)).unwrap();
            control.query(api::Number::new(1).unwrap(), api::QueryText::new("milk").unwrap());

            struct Output<'a> {
                control: &'a Control,
                log: Vec<(&'static str, u64)>,
            }
            impl io::Write for Output<'_> {
                fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                    match api::decode(bytes).unwrap() {
                        Message::V01(api::Route::Query { id, .. }) => {
                            self.log.push(("query", id.get()));
                            if id.get() == 2 {
                                self.control.events.send(Event::Disconnected(1)).unwrap();
                            }
                        }
                        Message::V01(api::Route::NotificationActivate { id, action: 17 }) => {
                            self.log.push(("notice", 0));
                            // Enter on query 1, then a newer query, both
                            // before the notification's reply.
                            self.control.open_result(api::Number::new(1).unwrap(), 5);
                            self.control
                                .query(api::Number::new(2).unwrap(), api::QueryText::new("tea").unwrap());
                            let reply = Message::V01(api::Route::NotificationActivated { id, accepted: true });
                            self.control.events.send(Event::Received(1, reply)).unwrap();
                        }
                        Message::V01(api::Route::OpenResult { id, action: 5 }) => {
                            self.log.push(("open", id.get()));
                            let reply = Message::V01(api::Route::Activated {
                                section: api::Section::FIRST,
                                id,
                                accepted: true,
                            });
                            self.control.events.send(Event::Received(1, reply)).unwrap();
                        }
                        Message::V01(api::Route::Initialize { .. }) => {}
                        other => panic!("unexpected message {other:?}"),
                    }
                    Ok(bytes.len())
                }

                fn flush(&mut self) -> io::Result<()> {
                    Ok(())
                }
            }
            let mut output = Output {
                control: &control,
                log: Vec::new(),
            };
            let error = connection
                .exchange(Id::parse("test@wisp").unwrap(), Instant::now(), STARTUP, &mut output)
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::BrokenPipe, "{:?}", output.log);
            assert_eq!(output.log, [("query", 1), ("notice", 0), ("open", 1), ("query", 2)]);
        });
    }

    #[test]
    fn a_query_waiting_for_its_first_companion_never_goes_stale() {
        let (events, _input) = mpsc::sync_channel(QUEUE);
        let control = Control {
            events,
            stopping: Stop::new().unwrap(),
            environment: Mutex::default(),
            settings: Mutex::default(),
            shortcut: Mutex::default(),
            launcher: Mutex::default(),
        };
        let id = api::Number::new(3).unwrap();
        control.query(id, api::QueryText::new("milk").unwrap());
        let old = Instant::now().checked_sub(QUERY_REPLAY * 2).unwrap();
        control.launcher.lock().unwrap().query.as_mut().unwrap().asked = old;
        // Slow startup: never delivered, so it is still sent.
        assert_eq!(control.query_after(None, None).map(|(id, _)| id), Some(id));
        // Delivered once and old: a restarted companion is not asked again.
        assert_eq!(control.query_after(None, None), None);
    }

    #[test]
    fn clock_click_and_scroll_follow_the_displayed_face() {
        on_plugin_stack(|| {
            let mut host = super::super::Host::default();
            let mut inputs = Vec::new();
            let mut add_clock = |name, generation, text| {
                let (events, input) = mpsc::sync_channel(QUEUE);
                let id = Id::parse(name).unwrap();
                host.workers.insert(
                    id,
                    Worker {
                        mailbox: Arc::new(Mailbox::new(HWND::default())),
                        views: BTreeMap::new(),
                        attention: BTreeSet::new(),
                        icons: BTreeMap::new(),
                        keys: Box::default(),
                        open: Vec::new(),
                        clock: Some((
                            generation,
                            api::ClockFace {
                                text: api::Text::optional(text),
                                ..Default::default()
                            },
                        )),
                        tiles: BTreeMap::new(),
                        control: Arc::new(Control {
                            events,
                            stopping: Stop::new().unwrap(),
                            settings: Mutex::default(),
                            environment: Mutex::default(),
                            shortcut: Mutex::default(),
                            launcher: Mutex::default(),
                        }),
                        thread: None,
                    },
                );
                inputs.push(input);
                id
            };
            let second = add_clock("b@wisp", 8, "22:00");
            let first = add_clock("a@wisp", 7, "21:00");
            assert_eq!(host.clock_target(), Some((first, 7)));
            assert_eq!(host.clock_face().unwrap().text.as_ref().unwrap().as_str(), "21:00");
            assert!(host.clock_activate(api::ClockInput::Click));
            assert!(matches!(
                inputs[1].try_recv(),
                Ok(Event::Clock(7, api::ClockInput::Click))
            ));
            assert!(inputs[0].try_recv().is_err());

            host.workers.get_mut(&first).unwrap().clock = None;
            let scroll = api::ClockInput::Scroll(NonZeroI16::new(-1).unwrap());
            assert_eq!(host.clock_target(), Some((second, 8)));
            assert_eq!(host.clock_face().unwrap().text.as_ref().unwrap().as_str(), "22:00");
            assert!(host.clock_activate(scroll));
            assert!(matches!(inputs[0].try_recv(), Ok(Event::Clock(8, input)) if input == scroll));
            assert!(inputs[1].try_recv().is_err());
        });
    }

    #[test]
    fn connection_sends_settings_after_handshake_and_only_when_effective_values_change() {
        on_plugin_stack(connection_sends_settings_after_handshake_and_only_when_effective_values_change_body);
    }

    fn connection_sends_settings_after_handshake_and_only_when_effective_values_change_body() {
        let data = tempfile::tempdir().unwrap();
        let id = Id::parse("test@wisp").unwrap();
        let folder = data.path().join("plugins").join(id.as_str());
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("plugin.toml"),
            r#"
id = "test@wisp"
api = "0.1"
extension = "dock-section"
executable = "test.exe"
[[setting]]
key = "show"
label = "Show"
type = "toggle"
default = true
"#,
        )
        .unwrap();
        let package = manifest::package(data.path(), id).unwrap();
        let ready = Message::V01(api::Route::Initialized { id: api::Number::MIN });
        for declared in [&package.settings[..], &[][..]] {
            let (events, input) = mpsc::sync_channel(QUEUE);
            let control = Control {
                events,
                stopping: Stop::new().unwrap(),
                environment: Mutex::default(),
                shortcut: Mutex::default(),
                launcher: Mutex::default(),
                settings: Mutex::new(Some(Values::from([("show".into(), settings::Value::Number(1))]))),
            };
            let failure = Mutex::new(None);
            let mailbox = Mailbox::new(HWND::default());
            let connection = Connection {
                mailbox: &mailbox,
                input: &input,
                control: &control,
                settings: declared,
                section_count: 1,
                shortcut_count: 1,
                tile_count: 1,
                clock_declared: false,
                expects_view: true,
                failure: &failure,
                epoch: 1,
            };
            for event in [
                Event::Received(1, ready.clone()),
                Event::ContextChanged,
                Event::ContextChanged,
                Event::Disconnected(1),
            ] {
                control.events.send(event).unwrap();
            }
            struct Output<'a> {
                control: &'a Control,
                sent: Vec<Message>,
            }
            impl io::Write for Output<'_> {
                fn write(&mut self, frame: &[u8]) -> io::Result<usize> {
                    let message = api::decode(frame).unwrap();
                    if let Message::V01(api::Route::Settings(values)) = &message {
                        let (_, value) = values.iter().next().unwrap();
                        *self.control.settings.lock().unwrap() = Some(Values::from([
                            ("show".into(), settings::Value::Toggle(false)),
                            (
                                "unknown".into(),
                                settings::Value::Toggle(*value == api::SettingValue::Toggle(true)),
                            ),
                        ]));
                    }
                    self.sent.push(message);
                    Ok(frame.len())
                }
                fn flush(&mut self) -> io::Result<()> {
                    Ok(())
                }
            }
            let mut output = Output {
                control: &control,
                sent: Vec::new(),
            };
            let error = connection
                .exchange(id, Instant::now(), STARTUP, &mut output)
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
            assert!(matches!(output.sent[0], Message::V01(api::Route::Initialize { .. })));
            let sent: Vec<_> = output.sent[1..]
                .iter()
                .map(|message| {
                    let Message::V01(api::Route::Settings(values)) = message else {
                        panic!("expected settings")
                    };
                    values.iter().next().unwrap()
                })
                .collect();
            let expected: &[_] = if declared.is_empty() {
                &[]
            } else {
                &[
                    ("show", &api::SettingValue::Toggle(true)),
                    ("show", &api::SettingValue::Toggle(false)),
                ]
            };
            assert_eq!(sent, expected);
        }
    }

    #[test]
    fn environment_is_sent_after_handshake_and_coalesces_changes() {
        on_plugin_stack(environment_is_sent_after_handshake_and_coalesces_changes_body);
    }

    fn environment_is_sent_after_handshake_and_coalesces_changes_body() {
        let (events, input) = mpsc::sync_channel(QUEUE);
        let initial = api::Environment {
            dark: true,
            accent: [18, 40, 90],
            edge: api::Edge::Bottom,
            dpi: std::num::NonZeroU16::new(96).unwrap(),
            language: api::Text::new("en-US").unwrap(),
            reduced_motion: false,
        };
        let mut updated = initial.clone();
        updated.dpi = std::num::NonZeroU16::new(144).unwrap();
        updated.edge = api::Edge::Left;
        let control = Control {
            events,
            stopping: Stop::new().unwrap(),
            settings: Mutex::default(),
            environment: Mutex::new(Some(initial.clone())),
            shortcut: Mutex::default(),
            launcher: Mutex::default(),
        };
        for event in [
            Event::ContextChanged,
            Event::Received(1, Message::V01(api::Route::Initialized { id: api::Number::MIN })),
            Event::ContextChanged,
            Event::ContextChanged,
            Event::ContextChanged,
            Event::Disconnected(1),
        ] {
            control.events.send(event).unwrap();
        }
        let failure = Mutex::new(None);
        let mailbox = Mailbox::new(HWND::default());
        let connection = Connection {
            mailbox: &mailbox,
            input: &input,
            control: &control,
            settings: &[],
            section_count: 2,
            shortcut_count: 0,
            tile_count: 2,
            clock_declared: false,
            expects_view: true,
            failure: &failure,
            epoch: 1,
        };

        struct Output<'a> {
            environment: &'a Mutex<Option<api::Environment>>,
            update: Option<api::Environment>,
            sent: Vec<Message>,
        }
        impl io::Write for Output<'_> {
            fn write(&mut self, frame: &[u8]) -> io::Result<usize> {
                let message = api::decode(frame).unwrap();
                if matches!(message, Message::V01(api::Route::Environment(_)))
                    && let Some(updated) = self.update.take()
                {
                    let mut current = self.environment.lock().unwrap();
                    current.as_mut().unwrap().dpi = std::num::NonZeroU16::new(120).unwrap();
                    *current = Some(updated);
                }
                self.sent.push(message);
                Ok(frame.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let mut output = Output {
            environment: &control.environment,
            update: Some(updated.clone()),
            sent: Vec::new(),
        };
        let error = connection
            .exchange(Id::parse("test@wisp").unwrap(), Instant::now(), STARTUP, &mut output)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert!(matches!(output.sent[0], Message::V01(api::Route::Initialize { .. })));
        assert_eq!(
            output.sent[1..],
            [
                Message::V01(api::Route::Environment(initial)),
                Message::V01(api::Route::Environment(updated)),
            ]
        );
    }

    #[test]
    fn startup_deadline_expires_without_a_response() {
        on_plugin_stack(startup_deadline_expires_without_a_response_body);
    }

    fn startup_deadline_expires_without_a_response_body() {
        let (events, input) = mpsc::sync_channel(1);
        let control = Control {
            events,
            stopping: Stop::new().unwrap(),
            settings: Mutex::default(),
            environment: Mutex::default(),
            shortcut: Mutex::default(),
            launcher: Mutex::default(),
        };
        let failure = Mutex::new(None);
        let mailbox = Mailbox::new(HWND::default());
        let connection = Connection {
            mailbox: &mailbox,
            input: &input,
            control: &control,
            settings: &[],
            section_count: 1,
            shortcut_count: 0,
            tile_count: 1,
            clock_declared: false,
            expects_view: true,
            failure: &failure,
            epoch: 1,
        };
        let started = Instant::now();
        let startup = Duration::from_millis(50);
        assert_eq!(
            connection
                .exchange_with(
                    Id::parse("test@wisp").unwrap(),
                    started,
                    startup,
                    |message, deadline| {
                        assert!(matches!(message, Message::V01(api::Route::Initialize { .. })));
                        assert_eq!(deadline, Some(started + startup));
                        Ok(())
                    }
                )
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut,
        );
    }

    #[test]
    fn frame_budget_caps_bursts_and_refills() {
        let mut budget = FrameBudget::new(2.0, 0.0);
        budget.charge("test budget").unwrap();
        budget.charge("test budget").unwrap();
        assert_eq!(
            budget.charge("test budget").unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        budget.per_second = 1.0;
        budget.last -= Duration::from_secs(10);
        budget.charge("test budget").unwrap();
        budget.charge("test budget").unwrap();
        assert_eq!(
            budget.charge("test budget").unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn expired_deadline_wins_even_when_events_are_queued() {
        let (send, input) = mpsc::sync_channel(1);
        send.send(Event::Disconnected(99)).unwrap();
        assert_eq!(
            receive(&input, || false, Some(Instant::now())).err().unwrap().kind(),
            io::ErrorKind::TimedOut
        );
    }
}
