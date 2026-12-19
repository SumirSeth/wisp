use super::*;
use crate::plugins::Host;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicUsize;
use tempfile::TempDir;
use windows::Win32::Foundation::{FILETIME, HANDLE};
use windows::Win32::System::{
    Diagnostics::ToolHelp::*,
    ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX},
    Threading::{
        GetCurrentProcess, GetProcessHandleCount, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_VM_READ,
    },
};
use windows::core::Owned;

const RETRY: Duration = Duration::from_millis(30);
static PLUGIN_THREADS: AtomicUsize = AtomicUsize::new(0);

pub(super) struct PluginThread;

impl PluginThread {
    pub(super) fn start() -> Self {
        PLUGIN_THREADS.fetch_add(1, Ordering::Relaxed);
        Self
    }
}

impl Drop for PluginThread {
    fn drop(&mut self) {
        PLUGIN_THREADS.fetch_sub(1, Ordering::Relaxed);
    }
}

fn package(id: &str, executable_var: &str) -> (TempDir, Id) {
    let exe = PathBuf::from(std::env::var_os(executable_var).expect(executable_var));
    let root = tempfile::Builder::new().prefix("plugin data ").tempdir().unwrap();
    let package = root.path().join("plugins").join(id);
    std::fs::create_dir_all(&package).unwrap();
    std::fs::copy(exe, package.join("companion.exe")).unwrap();
    std::fs::write(
        package.join("plugin.toml"),
        format!(
            "id = '{id}'\napi = '0.1'\nextension = 'dock-section'\nexecutable = 'companion.exe'\n[[tile]]\nid = 'fixture-tile'\nname = 'Fixture tile'\n[[shortcut]]\nid = 'fixture-shortcut'\nname = 'Fixture shortcut'\n"
        ),
    )
    .unwrap();
    (root, Id::parse(id).unwrap())
}

fn wait_for<T>(step: &str, timeout: Duration, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(result) = check() {
            return result;
        }
        assert!(Instant::now() < deadline, "plugin test timed out: {step}");
        // Sample the test harness only. The worker and companion block on events.
        thread::sleep(Duration::from_millis(2));
    }
}

fn view(worker: &Worker, after: u64) -> (Revision, Option<wisp_plugin_api::DockView>) {
    let step = if after == 0 { "first view" } else { "view after restart" };
    wait_for(step, STARTUP + Duration::from_secs(5), || match worker.mailbox.take() {
        Some(Update::View(revision, value)) if revision.generation > after => Some((revision, value)),
        _ => None,
    })
}

fn tile_view(worker: &Worker, after: Option<TileRevision>) -> (TileRevision, wisp_plugin_api::Tile) {
    wait_for("tile view", STARTUP + Duration::from_secs(5), || {
        worker
            .mailbox
            .take_updates()
            .tiles
            .into_values()
            .find_map(|(revision, view)| {
                let view = view?;
                after
                    .is_none_or(|after| revision.number > after.number)
                    .then_some((revision, view))
            })
    })
}

fn stop(mut worker: Worker) {
    worker.stop();
    wait_for("stop and release resources", Duration::from_secs(10), || {
        worker.finished().then_some(())
    });
    worker.thread.take().unwrap().join().unwrap();
}

fn start(root: &Path, id: Id) -> Worker {
    Worker::start_with(HWND::default(), root, id, None, None, RETRY).unwrap()
}

fn children() -> Vec<u32> {
    unsafe {
        let processes = Owned::new(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).unwrap());
        let mut process = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        Process32FirstW(*processes, &mut process).unwrap();
        let mut children = Vec::new();
        loop {
            if process.th32ParentProcessID == std::process::id() {
                children.push(process.th32ProcessID);
            }
            if Process32NextW(*processes, &mut process).is_err() {
                break;
            }
        }
        children
    }
}

fn private_bytes(process: HANDLE) -> usize {
    let mut value = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    unsafe {
        K32GetProcessMemoryInfo(process, (&raw mut value).cast::<PROCESS_MEMORY_COUNTERS>(), value.cb)
            .ok()
            .unwrap()
    };
    value.PrivateUsage
}

fn cpu_ticks(process: HANDLE) -> u64 {
    let (mut created, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user).unwrap() };
    let ticks = |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    ticks(kernel) + ticks(user)
}

#[derive(Debug)]
struct Resources {
    handles: u32,
    plugin_threads: usize,
    children: Vec<u32>,
    private_bytes: usize,
}

fn resources() -> Resources {
    let process = unsafe { GetCurrentProcess() };
    let mut handles = 0;
    unsafe { GetProcessHandleCount(process, &mut handles).unwrap() };
    Resources {
        handles,
        plugin_threads: PLUGIN_THREADS.load(Ordering::Relaxed),
        children: children(),
        private_bytes: private_bytes(process),
    }
}

fn settled(baseline: &Resources) -> Resources {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let live = resources();
        if live.handles <= baseline.handles + 2 && live.plugin_threads == 0 && live.children == baseline.children {
            // These are the actual Wisp-owned job, process, pipe, cancellation
            // and event handles. The total process count can also include
            // transient Windows runtime and test-runner handles.
            assert_eq!(super::super::transport::live_handles(), 0);
            return live;
        }
        assert!(
            Instant::now() < deadline,
            "resources did not settle: {baseline:?} -> {live:?}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "requires an isolated APPDATA and the built plugin_test_companion example"]
fn windows_tile_toggles_and_notifications_are_rate_limited() {
    use wisp_plugin_api::TileState;
    let (root, id) = package("fixture@wisp", "WISP_PLUGIN_TEST_FIXTURE");
    let worker = start(root.path(), id);
    let (mut tiles, mut notices) = (Vec::new(), Vec::new());
    wait_for(
        "a tile and the notification burst",
        STARTUP + Duration::from_secs(5),
        || {
            let changes = worker.mailbox.take_updates();
            tiles.extend(
                changes
                    .tiles
                    .into_values()
                    .filter_map(|(revision, view)| Some((revision, view?))),
            );
            notices.extend(changes.notices);
            (!tiles.is_empty() && notices.len() >= 3).then_some(())
        },
    );
    let (revision, tile) = tiles.pop().unwrap();
    assert_eq!(tile.label.as_str(), "Fixture tile");
    assert_eq!(tile.state, TileState::Off);
    assert_eq!(tile.action, Some(5));
    worker.tile_activate(revision, 5);
    let (_, tile) = tile_view(&worker, Some(revision));
    assert_eq!(tile.state, TileState::On);
    // The companion sent four at once: three accepted, one dropped.
    thread::sleep(Duration::from_millis(100));
    notices.extend(worker.mailbox.take_updates().notices);
    assert_eq!(notices.len(), 3);
    assert_eq!(notices[0].title.as_str(), "Fixture 1");
    stop(worker);
}

#[test]
#[ignore = "requires an isolated APPDATA and the built plugin_test_companion example"]
fn windows_clock_accepts_input_and_clears_on_crash() {
    let (root, id) = package("fixture@wisp", "WISP_PLUGIN_TEST_FIXTURE");
    let folder = root.path().join("plugins").join(id.as_str());
    std::fs::rename(folder.join("companion.exe"), folder.join("clock-companion.exe")).unwrap();
    let manifest = folder.join("plugin.toml");
    let text = std::fs::read_to_string(&manifest)
        .unwrap()
        .replace("companion.exe", "clock-companion.exe");
    std::fs::write(&manifest, format!("{text}\n[clock]\n")).unwrap();

    let config = BTreeMap::from([(id.as_str().to_owned(), true)]);
    let mut host = Host::default();
    host.configure(HWND::default(), &config, Default::default(), || {
        root.path().to_path_buf()
    });
    let timeout = STARTUP + Duration::from_secs(5);
    let target = wait_for("first clock face", timeout, || {
        host.take_updates(HWND::default());
        host.clock_target()
    });
    assert!(host.clock_face().is_some());
    let scroll = api::ClockInput::Scroll(NonZeroI16::MIN);
    assert!(host.clock_activate(scroll));
    wait_for("scroll sets the face", timeout, || {
        host.take_updates(HWND::default());
        host.clock_face()
            .is_some_and(|face| face.progress == Some(640))
            .then_some(())
    });
    host.query(id, api::Number::MIN, api::Text::new("crash").unwrap());
    wait_for("clock face from the restarted plugin", timeout, || {
        host.take_updates(HWND::default());
        host.clock_target()
            .filter(|&(plugin, generation)| plugin == id && generation > target.1)
    });
    assert!(host.clock_activate(api::ClockInput::Click));
    wait_for("click withdraws the face", timeout, || {
        host.take_updates(HWND::default());
        (host.clock_target().is_none() && host.clock_face().is_none()).then_some(())
    });
    assert!(!host.clock_activate(scroll));
    stop(host.workers.remove(&id).unwrap());
}

#[test]
#[ignore = "requires an isolated APPDATA and the built plugin_test_companion example"]
fn windows_queued_shortcut_survives_request_timeout() {
    let (root, id) = package("fixture@wisp", "WISP_PLUGIN_TEST_FIXTURE");
    let worker = start(root.path(), id);
    let (revision, _) = view(&worker, 0);
    worker.activate(revision, 2);
    // The fixture republishes its tile before withholding the activation reply.
    let initial = TileRevision {
        generation: revision.generation,
        tile: api::TileIndex::FIRST,
        number: api::Number::MIN,
    };
    let _ = tile_view(&worker, Some(initial));
    worker.shortcut(0);
    wait_for(
        "queued shortcut after restart",
        STARTUP + REQUEST + Duration::from_secs(5),
        || {
            worker
                .mailbox
                .take_updates()
                .tiles
                .into_values()
                .find_map(|(tile_revision, tile)| {
                    (tile_revision.generation > revision.generation && tile?.state == api::TileState::On).then_some(())
                })
        },
    );
    stop(worker);
}

#[test]
#[ignore = "requires an isolated APPDATA and the built plugin_test_companion example"]
fn windows_disabling_a_plugin_removes_its_tiles_and_keeps_its_data() {
    let (root, id) = package("fixture@wisp", "WISP_PLUGIN_TEST_FIXTURE");
    let config = BTreeMap::from([(id.as_str().to_owned(), true)]);
    let mut host = Host::default();
    host.configure_with(
        &config,
        || false,
        |root, id| Worker::start_with(HWND::default(), root, id, None, None, RETRY),
        || root.path().to_path_buf(),
    );
    wait_for("a tile in the host", STARTUP + Duration::from_secs(5), || {
        host.take_updates(HWND::default());
        (!host.tiles().is_empty()).then_some(())
    });
    assert_eq!(host.tiles().len(), 1);
    let saved_file = root
        .path()
        .join(manifest::PLUGIN_DATA)
        .join(id.as_str())
        .join("fixture.txt");
    assert_eq!(std::fs::read_to_string(&saved_file).unwrap(), "plugin data");
    host.configure_with(
        &BTreeMap::new(),
        || false,
        |_, _| panic!("restarted a disabled plugin"),
        || root.path().to_path_buf(),
    );
    wait_for("the tile to disappear", Duration::from_secs(10), || {
        host.take_updates(HWND::default());
        host.tiles().is_empty().then_some(())
    });
    assert_eq!(std::fs::read_to_string(saved_file).unwrap(), "plugin data");
}

#[test]
#[ignore = "requires an isolated APPDATA and the built plugin_test_companion example"]
fn windows_uninstall_stops_only_the_target_worker() {
    let (root, id) = package("fixture@wisp", "WISP_PLUGIN_TEST_FIXTURE");
    let (other_root, _) = package("fixture@wisp", "WISP_PLUGIN_TEST_FIXTURE");
    let baseline = children();
    let other = start(other_root.path(), id);
    let _ = view(&other, 0);
    let with_other = children();
    assert_eq!(with_other.len(), baseline.len() + 1);
    let worker = start(root.path(), id);
    let _ = view(&worker, 0);
    assert_eq!(children().len(), baseline.len() + 2);

    crate::plugins::store::uninstall(id, root.path()).unwrap();
    assert!(!root.path().join("plugins").join(id.as_str()).exists());
    assert_eq!(children(), with_other);
    assert!(!other.finished());
    stop(worker);
    stop(other);
}

#[test]
#[ignore = "requires an isolated APPDATA and the built plugin_test_companion example"]
fn windows_update_stops_the_worker_before_replacing_its_package() {
    let (root, id) = package("fixture@wisp", "WISP_PLUGIN_TEST_FIXTURE");
    let baseline = children();
    let worker = start(root.path(), id);
    let _ = view(&worker, 0);
    let running = children();
    assert_eq!(running.len(), baseline.len() + 1);
    crate::plugins::store::update_running_fixture(id, root.path(), || {
        assert_eq!(children(), running);
        assert!(!worker.finished());
    })
    .unwrap();
    assert_eq!(children(), baseline);
    assert!(worker.finished());
    let installed = root.path().join("plugins").join(id.as_str());
    assert!(!installed.join("companion.exe").exists());
    assert!(
        std::fs::read_to_string(installed.join("plugin.toml"))
            .unwrap()
            .contains("tray-flyout")
    );
    stop(worker);
}

#[test]
#[ignore = "requires an isolated APPDATA and the built plugin_test_companion example"]
fn windows_plugin_soak() {
    let (root, id) = package("fixture@wisp", "WISP_PLUGIN_TEST_FIXTURE");
    let cycle = |crash| {
        let worker = start(root.path(), id);
        let (first, body) = view(&worker, 0);
        assert_eq!(body.unwrap().tooltip.as_str(), "Fixture playing");
        if crash {
            worker.activate(first, 1);
            assert!(view(&worker, first.generation).1.is_some());
        }
        stop(worker);
    };
    for _ in 0..24 {
        cycle(true);
    }
    let baseline = resources();
    let mut peak = baseline.private_bytes;
    for index in 0..240 {
        cycle(true);
        if index % 20 == 19 {
            let live = settled(&baseline);
            peak = peak.max(live.private_bytes);
            // Windows' allocator may keep freed pages committed. Bound retained
            // high water after warming the allocator and check again at every batch.
            assert!(
                live.private_bytes <= baseline.private_bytes + 2 * 1024 * 1024,
                "baseline {baseline:?}, now {live:?}"
            );
        }
    }
    let worker = start(root.path(), id);
    let (first, _) = view(&worker, 0);
    worker.activate(first, 2);
    assert!(view(&worker, first.generation).1.is_some());
    stop(worker);
    let after = settled(&baseline);
    eprintln!(
        "240 crash/restart and disable cycles. Baseline {baseline:?}, final {:?}, sampled private peak {peak} bytes",
        after
    );
}

#[test]
#[ignore = "requires an isolated APPDATA and the built plugin_test_companion example"]
fn windows_launcher_queries_supersede_and_recover_from_a_crash() {
    let (root, id) = package("fixture@wisp", "WISP_PLUGIN_TEST_FIXTURE");
    let worker = start(root.path(), id);
    let text = |text: &str| wisp_plugin_api::QueryText::new(text).unwrap();
    let number = |value: u64| wisp_plugin_api::Number::new(value).unwrap();
    worker.query(number(1), text(""));
    let (mut initial_view, mut answered) = (None, false);
    let first_view = wait_for("first view and empty startup query", Duration::from_secs(10), || {
        let changes = worker.mailbox.take_updates();
        initial_view = initial_view.or_else(|| changes.views.into_values().next().map(|(revision, _)| revision));
        answered |= changes.launcher.is_some_and(|update| update.id == number(1));
        initial_view.filter(|_| answered)
    });
    // A slow query is superseded before its late rows reach the mailbox.
    worker.query(number(2), text("slow"));
    worker.query(number(3), text("three"));
    let update = wait_for("superseding launcher query", Duration::from_secs(10), || {
        worker
            .mailbox
            .take_updates()
            .launcher
            .filter(|update| update.id == number(3))
    });
    assert_eq!(update.items.len(), 1);
    assert_eq!(update.items[0].title.as_str(), "Fixture result");
    // Opening a row reuses the query ID and gets an Activate-style reply.
    worker.open_result(number(3), 1);
    worker.query(number(5), text("five"));
    let update = wait_for("query after opening a row", Duration::from_secs(10), || {
        worker
            .mailbox
            .take_updates()
            .launcher
            .filter(|update| update.id == number(5))
    });
    assert_eq!(update.items.len(), 1);
    // This query makes the fixture exit. The worker restarts with a new generation.
    worker.query(number(6), text("crash"));
    let (restarted, _) = view(&worker, first_view.generation);
    assert!(restarted.generation > first_view.generation);
    worker.query(number(7), text("seven"));
    let update = wait_for("launcher query after restart", Duration::from_secs(10), || {
        worker
            .mailbox
            .take_updates()
            .launcher
            .filter(|update| update.id == number(7))
    });
    assert_eq!(update.items.len(), 1);
    stop(worker);
}

#[test]
#[ignore = "requires an isolated APPDATA and the separately built media companion"]
fn windows_live_media_companion() {
    let (root, id) = package("media@wisp", "WISP_PLUGIN_TEST_MEDIA");
    let this = unsafe { GetCurrentProcess() };
    let warm = start(root.path(), id);
    view(&warm, 0);
    stop(warm);
    let baseline = resources();
    let off = cpu_ticks(this);
    thread::sleep(Duration::from_secs(3));
    let off = cpu_ticks(this) - off;
    let worker = start(root.path(), id);
    let (revision, body) = view(&worker, 0);
    let child_ids = children();
    let id = child_ids
        .into_iter()
        .find(|id| !baseline.children.contains(id))
        .unwrap();
    let child =
        unsafe { Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, false, id).unwrap()) };
    let on = cpu_ticks(this);
    let child_on = cpu_ticks(*child);
    thread::sleep(Duration::from_secs(3));
    eprintln!(
        "Media generation {}, view visible {}, card {:?}, 3 s idle CPU 100 ns ticks: host off {off}, host on {}, child {}; child private bytes {}",
        revision.generation,
        body.is_some(),
        body.as_ref().and_then(|body| body.card.as_ref()).map(|card| (
            card.title.as_str().len(),
            card.subtitle.is_some(),
            card.app.is_some(),
            card.art.as_ref().map(wisp_plugin_api::Art::side)
        )),
        cpu_ticks(this) - on,
        cpu_ticks(*child) - child_on,
        private_bytes(*child)
    );
    // Saves the card's image as raw RGB rows to look at by hand.
    if let (Ok(path), Some(art)) = (
        std::env::var("WISP_PLUGIN_TEST_ART_OUT"),
        body.as_ref().and_then(|body| body.card.as_ref()?.art.as_ref()),
    ) {
        std::fs::write(path, art.rgb()).unwrap();
    }
    drop(child);
    stop(worker);
    settled(&baseline);
}

#[test]
#[ignore = "requires a separately started, muted MediaPlayer fixture and isolated APPDATA"]
fn windows_media_pause_and_resume() {
    use wisp_plugin_api::Action;
    use wisp_plugin_api::Icon;

    let expected = std::env::var("WISP_PLUGIN_TEST_MEDIA_SOURCE").unwrap();
    let (root, id) = package("media@wisp", "WISP_PLUGIN_TEST_MEDIA");
    let worker = start(root.path(), id);
    let control = |icon| {
        wait_for(
            "expected control on the muted media fixture",
            Duration::from_secs(6),
            || {
                let Update::View(revision, Some(body)) = worker.mailbox.take()? else {
                    return None;
                };
                let app = body.card.as_ref()?.app.as_ref()?;
                if !app
                    .as_str()
                    .rsplit(['\\', '/', '!'])
                    .next()
                    .is_some_and(|name| name.eq_ignore_ascii_case(&expected))
                {
                    return None;
                }
                let action = body.buttons().iter().find(|button| button.icon == icon)?.action?;
                let Action::Plugin(action) = action else { return None };
                Some((revision, action))
            },
        )
    };
    let (playing, pause) = control(Icon::Pause);
    worker.activate(playing, pause);
    let (paused, play) = control(Icon::Play);
    assert!(paused.number > playing.number);
    worker.activate(paused, play);
    assert!(control(Icon::Pause).0.number > paused.number);
    stop(worker);
}
