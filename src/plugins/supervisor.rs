use super::{
    Id, Mailbox, Revision, Update, View, manifest,
    transport::{Process, Stop},
};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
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
const QUEUE: usize = 16;
static GENERATION: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
mod windows_tests;

#[allow(clippy::large_enum_variant)] // There are only QUEUE preallocated message slots.
enum Event {
    Stop,
    Activate(Revision, u16),
    Received(u64, Message),
    Disconnected(u64),
}

pub(super) struct Worker {
    pub mailbox: Arc<Mailbox>,
    pub view: Option<View>,
    control: Arc<Control>,
    thread: Option<JoinHandle<()>>,
}

struct Control {
    events: SyncSender<Event>,
    stopping: Stop,
}

impl Control {
    fn stop(&self) {
        self.stopping.set();
        let _ = self.events.try_send(Event::Stop);
    }
}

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
    pub fn start(hwnd: HWND, data: &Path, id: Id) -> Option<Self> {
        Self::start_with(hwnd, data, id, Duration::from_secs(1))
    }

    fn start_with(hwnd: HWND, data: &Path, id: Id, retry: Duration) -> Option<Self> {
        let mailbox = Arc::new(Mailbox {
            hwnd: hwnd.0 as isize,
            state: Mutex::default(),
        });
        let stopping = Stop::new().ok()?;
        let (events, receiver) = mpsc::sync_channel(QUEUE);
        let control = Arc::new(Control { events, stopping });
        let thread = {
            let mailbox = mailbox.clone();
            let control = control.clone();
            let data = data.to_owned();
            thread::Builder::new()
                .name(format!("plugin {}", id.as_str()))
                .spawn(move || {
                    let run = || {
                        let root = manifest::plugins_dir(&data)?;
                        let Some(_registration) = Registration::new(root.join(id.as_str()), &control) else {
                            return Ok::<(), String>(());
                        };
                        let exe = manifest::executable(&root, id)?;
                        supervise(&exe, id, &mailbox, &control.stopping, &control.events, &receiver, retry);
                        Ok(())
                    };
                    if let Err(error) = run() {
                        mailbox.fail(io::ErrorKind::InvalidData);
                        eprintln!("Plugin {}: {error}", id.as_str());
                    }
                    mailbox.finish();
                })
                .ok()?
        };
        Some(Self {
            mailbox,
            view: None,
            control,
            thread: Some(thread),
        })
    }

    pub fn activate(&self, revision: Revision, action: u16) {
        let _ = self.control.events.try_send(Event::Activate(revision, action));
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
    exe: &Path,
    id: Id,
    mailbox: &Mailbox,
    stopping: &Stop,
    events: &SyncSender<Event>,
    input: &Receiver<Event>,
    retry: Duration,
) {
    let mut delay = retry;
    loop {
        let Ok(epoch) = GENERATION.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1)) else {
            return;
        };
        if stopping.is_set() {
            return;
        }
        let started = Instant::now();
        mailbox.starting();
        if let Err(error) = run(exe, id, mailbox, stopping, events, input, epoch)
            && !stopping.is_set()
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
            match receive(input, || stopping.is_set(), Some(until)) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::TimedOut => break,
                Err(_) => return,
            }
        }
        delay = (delay * 2).min(Duration::from_secs(60));
    }
}

fn run(
    exe: &Path,
    id: Id,
    mailbox: &Mailbox,
    stopping: &Stop,
    events: &SyncSender<Event>,
    input: &Receiver<Event>,
    epoch: u64,
) -> io::Result<()> {
    let started = Instant::now();
    let (process, pipe) = Process::start(exe, STARTUP, stopping)?;
    if stopping.is_set() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let connected = Arc::new(AtomicBool::new(true));
    let reader = {
        let mut pipe = pipe.clone();
        let events = events.clone();
        let connected = connected.clone();
        thread::Builder::new()
            .name("plugin pipe reader".into())
            .spawn(move || {
                while let Ok(message) = super::read_message(&mut pipe) {
                    if events.try_send(Event::Received(epoch, message)).is_err() {
                        break;
                    }
                }
                connected.store(false, Ordering::Release);
                let _ = events.try_send(Event::Disconnected(epoch));
            })?
    };
    let connection = Connection {
        mailbox,
        input,
        stopping,
        connected: &connected,
        epoch,
    };
    let result = connection.exchange(id, started, STARTUP, pipe.clone());
    pipe.stop();
    drop(process);
    let _ = reader.join();
    result
}

struct Connection<'a> {
    mailbox: &'a Mailbox,
    input: &'a Receiver<Event>,
    stopping: &'a Stop,
    connected: &'a AtomicBool,
    epoch: u64,
}

impl Connection<'_> {
    fn exchange(&self, id: Id, started: Instant, startup: Duration, mut output: impl io::Write) -> io::Result<()> {
        let tick = || started.elapsed().as_millis().try_into().unwrap_or(u64::MAX);
        let mut host = Host::starting(self.epoch, startup.as_millis() as u64);
        let result = (|| {
            let init = host.connected(tick(), id).map_err(io::Error::other)?;
            super::write_message(&init, &mut output)?;
            let mut latest = None;
            // Allow bursts of 16 views and refill at 32 per second.
            let mut budget = 16.0_f32;
            let mut last_view = Instant::now();
            loop {
                if !self.connected.load(Ordering::Acquire) {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                let deadline = host.deadline().map(|until| started + Duration::from_millis(until));
                match receive(self.input, || self.stopping.is_set(), deadline)? {
                    Event::Disconnected(epoch) if epoch == self.epoch => return Err(io::ErrorKind::BrokenPipe.into()),
                    Event::Received(epoch, message) if epoch == self.epoch => {
                        match host.received(epoch, tick(), message).map_err(io::Error::other)? {
                            HostEvent::View(revision, view) => {
                                let now = Instant::now();
                                budget = (budget + now.duration_since(last_view).as_secs_f32() * 32.0).min(16.0) - 1.0;
                                last_view = now;
                                if budget < 0.0 {
                                    return Err(io::Error::new(io::ErrorKind::InvalidData, "too many plugin views"));
                                }
                                latest.clone_from(&view);
                                self.mailbox.publish(Update::View(revision, view));
                            }
                            HostEvent::Initialized | HostEvent::Replied(_) => {}
                        }
                    }
                    Event::Activate(revision, action)
                        if latest
                            .as_ref()
                            .is_some_and(|view| view.has_action(api::Action::Plugin(action))) =>
                    {
                        let now = tick();
                        let until = now.saturating_add(REQUEST.as_millis() as u64);
                        if let Some(message) = host.activate(revision, action, now, until).map_err(io::Error::other)? {
                            super::write_message(&message, &mut output)?;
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

    #[test]
    fn startup_deadline_expires_without_a_response() {
        let (_send, input) = mpsc::sync_channel(1);
        let stopping = Stop::new().unwrap();
        let connected = AtomicBool::new(true);
        let mailbox = Mailbox {
            hwnd: 0,
            state: Mutex::default(),
        };
        let connection = Connection {
            mailbox: &mailbox,
            input: &input,
            stopping: &stopping,
            connected: &connected,
            epoch: 1,
        };
        assert_eq!(
            connection
                .exchange(
                    Id::parse("test@wisp").unwrap(),
                    Instant::now(),
                    Duration::from_millis(50),
                    io::sink()
                )
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut,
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
