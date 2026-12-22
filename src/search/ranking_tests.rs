//! Table-driven search ranking tests over a realistic fake app list.
//!
//! These tests exercise the pure search pieces the launcher assembles: command
//! results from `commands::search` with a fixed state, `Searcher::search` with
//! a fake Windows app list, and the same section grouping the launcher uses.
//! Real file hits, live window enumeration, launching and state changes need
//! Win32 or the worker threads and are covered by their own modules.

use crate::commands::{self, Command, State, audio, bluetooth, media, open_windows, wifi};
use crate::config::Config;
use crate::history::History;
use crate::indexer::AppEntry;
use crate::search::{Action, FileScope, Kind, ResultItem, Searcher};

fn app(name: &str, path: &str) -> AppEntry {
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let aliases = file
        .rsplit_once('.')
        .filter(|(stem, ext)| !stem.is_empty() && (ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("msc")))
        .map(|(stem, _)| vec![stem.to_lowercase()])
        .unwrap_or_default();
    AppEntry {
        name: name.into(),
        aliases,
        id: format!("apps:{name}"),
        path: Some(path.into()),
        shortcut: None,
        location: None,
    }
}

fn store(name: &str, family: &str) -> AppEntry {
    let package = family.split('!').next().unwrap_or(family);
    let aliases = match package {
        "Microsoft.WindowsCalculator_8wekyb3d8bbwe" => vec!["calc".into()],
        "Microsoft.WindowsTerminal_8wekyb3d8bbwe" => vec!["wt".into()],
        "Microsoft.Paint_8wekyb3d8bbwe" => vec!["mspaint".into()],
        "Microsoft.WindowsNotepad_8wekyb3d8bbwe" => vec!["notepad".into()],
        _ => Vec::new(),
    };
    let id = if family.contains('!') {
        family.to_string()
    } else {
        format!("{family}!App")
    };
    AppEntry {
        name: name.into(),
        aliases,
        id,
        path: None,
        shortcut: None,
        location: Some(format!(r"C:\Program Files\WindowsApps\{package}")),
    }
}

fn fake_apps() -> Vec<AppEntry> {
    let mut apps = vec![
        app("7-Zip File Manager", r"C:\Program Files\7-Zip\7zFM.exe"),
        app(
            "Adobe Acrobat Reader",
            r"C:\Program Files\Adobe\Acrobat DC\Acrobat\Acrobat.exe",
        ),
        app(
            "Android Studio",
            r"C:\Program Files\Android\Android Studio\bin\studio64.exe",
        ),
        app("Audacity", r"C:\Program Files\Audacity\audacity.exe"),
        app(
            "Blender",
            r"C:\Program Files\Blender Foundation\Blender 4.2\blender.exe",
        ),
        app(
            "Brave",
            r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe",
        ),
        store("Calculator", "Microsoft.WindowsCalculator_8wekyb3d8bbwe"),
        store("Calendar", "Microsoft.WindowsCalendar_8wekyb3d8bbwe"),
        store("Camera", "Microsoft.WindowsCamera_8wekyb3d8bbwe"),
        app("CapCut", r"C:\Users\me\AppData\Local\CapCut\CapCut.exe"),
        app("Character Map", r"C:\Windows\System32\charmap.exe"),
        store("Clock", "Microsoft.WindowsAlarm_8wekyb3d8bbwe"),
        app("Command Prompt", r"C:\Windows\System32\cmd.exe"),
        app("Control Panel", r"C:\Windows\System32\control.exe"),
        app("Device Manager", r"C:\Windows\System32\devmgmt.msc"),
        app("Discord", r"C:\Users\me\AppData\Local\Discord\app-1.0.9000\Discord.exe"),
        app("Disk Management", r"C:\Windows\System32\diskmgmt.msc"),
        app("Docker Desktop", r"C:\Program Files\Docker\Docker\Docker Desktop.exe"),
        app("Everything", r"C:\Program Files\Everything\Everything.exe"),
        app("Event Viewer", r"C:\Windows\System32\eventvwr.msc"),
        app("Excel", r"C:\Program Files\Microsoft Office\root\Office16\EXCEL.EXE"),
        app("Figma", r"C:\Users\me\AppData\Local\Figma\Figma.exe"),
        app("File Explorer", r"C:\Windows\explorer.exe"),
        app("Firefox", r"C:\Program Files\Mozilla Firefox\firefox.exe"),
        app("Git Bash", r"C:\Program Files\Git\git-bash.exe"),
        app(
            "GitHub Desktop",
            r"C:\Users\me\AppData\Local\GitHubDesktop\GitHubDesktop.exe",
        ),
        app("GIMP 3", r"C:\Program Files\GIMP 3\bin\gimp-3.0.exe"),
        app(
            "Google Chrome",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        ),
        app("Inkscape", r"C:\Program Files\Inkscape\bin\inkscape.exe"),
        app("Insomnia", r"C:\Users\me\AppData\Local\Programs\Insomnia\Insomnia.exe"),
        app(
            "IntelliJ IDEA Community Edition",
            r"C:\Program Files\JetBrains\IntelliJ IDEA\bin\idea64.exe",
        ),
        app("iTunes", r"C:\Program Files\iTunes\iTunes.exe"),
        store("Mail", "microsoft.windowscommunicationsapps_8wekyb3d8bbwe"),
        store("Maps", "Microsoft.WindowsMaps_8wekyb3d8bbwe"),
        app(
            "Microsoft Edge",
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        ),
        store("Microsoft Store", "Microsoft.WindowsStore_8wekyb3d8bbwe"),
        app(
            "Microsoft Teams",
            r"C:\Users\me\AppData\Local\Microsoft\Teams\current\Teams.exe",
        ),
        store("Movies & TV", "Microsoft.ZuneVideo_8wekyb3d8bbwe"),
        app(
            "NVIDIA Control Panel",
            r"C:\Program Files\NVIDIA Corporation\Control Panel Client\nvcplui.exe",
        ),
        app("Notepad", r"C:\Windows\System32\notepad.exe"),
        app("Notion", r"C:\Users\me\AppData\Local\Programs\Notion\Notion.exe"),
        app("OBS Studio", r"C:\Program Files\obs-studio\bin\64bit\obs64.exe"),
        app("Obsidian", r"C:\Users\me\AppData\Local\Programs\Obsidian\Obsidian.exe"),
        app(
            "OneNote",
            r"C:\Program Files\Microsoft Office\root\Office16\ONENOTE.EXE",
        ),
        app("Opera", r"C:\Users\me\AppData\Local\Programs\Opera\opera.exe"),
        app(
            "Outlook",
            r"C:\Program Files\Microsoft Office\root\Office16\OUTLOOK.EXE",
        ),
        store("Paint", "Microsoft.Paint_8wekyb3d8bbwe"),
        app("Performance Monitor", r"C:\Windows\System32\perfmon.exe"),
        store("Phone Link", "Microsoft.YourPhone_8wekyb3d8bbwe"),
        store("Photos", "Microsoft.Windows.Photos_8wekyb3d8bbwe"),
        app("Postman", r"C:\Users\me\AppData\Local\Postman\Postman.exe"),
        app(
            "PowerShell",
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
        ),
        app("PowerShell 7", r"C:\Program Files\PowerShell\7\pwsh.exe"),
        app("PowerToys", r"C:\Program Files\PowerToys\PowerToys.exe"),
        app(
            "PyCharm Community Edition",
            r"C:\Program Files\JetBrains\PyCharm\bin\pycharm64.exe",
        ),
        app("Quick Assist", r"C:\Windows\System32\quickassist.exe"),
        app("Registry Editor", r"C:\Windows\regedit.exe"),
        app("Remote Desktop Connection", r"C:\Windows\System32\mstsc.exe"),
        app("Resource Monitor", r"C:\Windows\System32\resmon.exe"),
        app("Services", r"C:\Windows\System32\services.msc"),
        store(
            "Settings",
            "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel",
        ),
        app("Signal", r"C:\Users\me\AppData\Local\Programs\Signal\Signal.exe"),
        app("Slack", r"C:\Users\me\AppData\Local\slack\app-4.36\slack.exe"),
        store("Snipping Tool", "Microsoft.ScreenSketch_8wekyb3d8bbwe"),
        store(
            "Solitaire & Casual Games",
            "Microsoft.MicrosoftSolitaireCollection_8wekyb3d8bbwe",
        ),
        app("Spotify", r"C:\Users\me\AppData\Roaming\Spotify\Spotify.exe"),
        app("Steam", r"C:\Program Files (x86)\Steam\steam.exe"),
        store("Sticky Notes", "Microsoft.MicrosoftStickyNotes_8wekyb3d8bbwe"),
        app("System Information", r"C:\Windows\System32\msinfo32.exe"),
        app("Task Manager", r"C:\Windows\System32\Taskmgr.exe"),
        app(
            "Telegram Desktop",
            r"C:\Users\me\AppData\Roaming\Telegram Desktop\Telegram.exe",
        ),
        app("Vivaldi", r"C:\Users\me\AppData\Local\Vivaldi\Application\vivaldi.exe"),
        app("VLC media player", r"C:\Program Files\VideoLAN\VLC\vlc.exe"),
        store("Voice Recorder", "Microsoft.WindowsSoundRecorder_8wekyb3d8bbwe"),
        app(
            "Visual Studio 2022",
            r"C:\Program Files\Microsoft Visual Studio\2022\Community\Common7\IDE\devenv.exe",
        ),
        app(
            "Visual Studio Code",
            r"C:\Users\me\AppData\Local\Programs\Microsoft VS Code\Code.exe",
        ),
        store("Weather", "Microsoft.BingWeather_8wekyb3d8bbwe"),
        app("WhatsApp", r"C:\Users\me\AppData\Local\Programs\WhatsApp\WhatsApp.exe"),
        app(
            "Windows Media Player",
            r"C:\Program Files\Windows Media Player\wmplayer.exe",
        ),
        app(
            "Windows PowerShell ISE",
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell_ise.exe",
        ),
        store("Windows Terminal", "Microsoft.WindowsTerminal_8wekyb3d8bbwe"),
        app("Word", r"C:\Program Files\Microsoft Office\root\Office16\WINWORD.EXE"),
        store("Xbox", "Microsoft.GamingApp_8wekyb3d8bbwe"),
        app("Zoom", r"C:\Users\me\AppData\Roaming\Zoom\bin\Zoom.exe"),
    ];
    apps.sort_by_cached_key(|a| a.name.to_lowercase());
    apps
}

fn ready_state() -> State {
    State {
        night_light: Some(false),
        power_saver: Some(false),
        plugged_in: Some(true),
        color_modes: Some([false, false]),
        wifi: Some(Some(wifi::State {
            on: true,
            network: Some("Home".into()),
            signal: Some(80),
        })),
        bluetooth: Some(Some(bluetooth::State {
            on: false,
            connected: Vec::new(),
        })),
        audio: Some(Some(audio::State {
            volume: 43,
            muted: false,
            device: "Speakers".into(),
        })),
        media: Some(Some(media::State {
            title: "Song".into(),
            artist: "Band".into(),
            app: "Spotify".into(),
            source_id: "Spotify.exe".into(),
            playing: true,
            art: None,
            logo: false,
        })),
        windows: vec![open_windows::Window {
            hwnd: 1,
            title: "README.md - runner - Visual Studio Code".into(),
            exe: r"C:\Apps\Code.exe".into(),
        }],
        ..State::default()
    }
}

/// Same stable section ordering as the launcher's `group_by_section`.
fn group_by_section(results: &mut [ResultItem]) {
    let mut first = [usize::MAX; 8];
    for (index, result) in results.iter().enumerate() {
        let section = &mut first[result.kind.section() as usize];
        *section = (*section).min(index);
    }
    results.sort_by_key(|result| first[result.kind.section() as usize]);
}

/// Results the launcher builds without file hits or surfaces: command results
/// first, then `Searcher`, grouped by section.
fn launcher_results(
    searcher: &mut Searcher,
    query: &str,
    apps: &[AppEntry],
    state: &State,
    config: &Config,
    history: &History,
) -> Vec<ResultItem> {
    let mut results = if commands::is_window_query(query) {
        commands::search(query, state)
    } else {
        let mut results = commands::search(query, state);
        results.extend(searcher.search(query, apps, history, config));
        results
    };
    group_by_section(&mut results);
    results
}

fn titles(results: &[ResultItem]) -> Vec<&str> {
    results.iter().map(|r| r.title.as_str()).collect()
}

fn signature(results: &[ResultItem]) -> Vec<(Kind, String)> {
    results.iter().map(|r| (r.kind, r.title.clone())).collect()
}

fn query_titles(query: &str) -> Vec<String> {
    let apps = fake_apps();
    let state = ready_state();
    let config = Config::default();
    let history = History::default();
    let mut searcher = Searcher::new();
    titles(&launcher_results(
        &mut searcher,
        query,
        &apps,
        &state,
        &config,
        &history,
    ))
    .into_iter()
    .map(str::to_owned)
    .collect()
}

struct Case {
    query: &'static str,
    kind: Kind,
    top: &'static str,
    top3: Option<&'static [&'static str]>,
}

#[test]
fn launcher_ranking_table() {
    use Kind::{App, Bang, Calc, Command, Shell, Url};

    let cases = [
        // Exact names.
        Case {
            query: "Notepad",
            kind: App,
            top: "Notepad",
            top3: None,
        },
        Case {
            query: "Sticky Notes",
            kind: App,
            top: "Sticky Notes",
            top3: None,
        },
        Case {
            query: "Visual Studio Code",
            kind: App,
            top: "Visual Studio Code",
            top3: None,
        },
        Case {
            query: "Visual Studio 2022",
            kind: App,
            top: "Visual Studio 2022",
            top3: None,
        },
        Case {
            query: "Command Prompt",
            kind: App,
            top: "Command Prompt",
            top3: None,
        },
        Case {
            query: "Windows Terminal",
            kind: App,
            top: "Windows Terminal",
            top3: None,
        },
        Case {
            query: "Task Manager",
            kind: App,
            top: "Task Manager",
            top3: None,
        },
        Case {
            query: "Registry Editor",
            kind: App,
            top: "Registry Editor",
            top3: None,
        },
        Case {
            query: "Microsoft Edge",
            kind: App,
            top: "Microsoft Edge",
            top3: None,
        },
        Case {
            query: "Google Chrome",
            kind: App,
            top: "Google Chrome",
            top3: None,
        },
        Case {
            query: "Firefox",
            kind: App,
            top: "Firefox",
            top3: None,
        },
        Case {
            query: "Spotify",
            kind: App,
            top: "Spotify",
            top3: None,
        },
        Case {
            query: "Slack",
            kind: App,
            top: "Slack",
            top3: None,
        },
        Case {
            query: "Discord",
            kind: App,
            top: "Discord",
            top3: None,
        },
        Case {
            query: "Steam",
            kind: App,
            top: "Steam",
            top3: None,
        },
        Case {
            query: "File Explorer",
            kind: App,
            top: "File Explorer",
            top3: None,
        },
        Case {
            query: "Settings",
            kind: Command,
            top: "Wisp Settings",
            top3: None,
        },
        Case {
            query: "Calculator",
            kind: App,
            top: "Calculator",
            top3: None,
        },
        Case {
            query: "Paint",
            kind: App,
            top: "Paint",
            top3: None,
        },
        Case {
            query: "Photos",
            kind: App,
            top: "Photos",
            top3: None,
        },
        Case {
            query: "PowerShell 7",
            kind: App,
            top: "PowerShell 7",
            top3: None,
        },
        Case {
            query: "Outlook",
            kind: App,
            top: "Outlook",
            top3: None,
        },
        Case {
            query: "OneNote",
            kind: App,
            top: "OneNote",
            top3: None,
        },
        Case {
            query: "Microsoft Teams",
            kind: App,
            top: "Microsoft Teams",
            top3: None,
        },
        Case {
            query: "Zoom",
            kind: App,
            top: "Zoom",
            top3: None,
        },
        Case {
            query: "OBS Studio",
            kind: App,
            top: "OBS Studio",
            top3: None,
        },
        Case {
            query: "VLC media player",
            kind: App,
            top: "VLC media player",
            top3: None,
        },
        Case {
            query: "7-Zip File Manager",
            kind: App,
            top: "7-Zip File Manager",
            top3: None,
        },
        Case {
            query: "Notion",
            kind: App,
            top: "Notion",
            top3: None,
        },
        Case {
            query: "Obsidian",
            kind: App,
            top: "Obsidian",
            top3: None,
        },
        Case {
            query: "Figma",
            kind: App,
            top: "Figma",
            top3: None,
        },
        Case {
            query: "GitHub Desktop",
            kind: App,
            top: "GitHub Desktop",
            top3: None,
        },
        // Prefixes, case and spacing.
        Case {
            query: "note",
            kind: App,
            top: "Notepad",
            top3: Some(&["Notepad", "Sticky Notes", "OneNote"]),
        },
        Case {
            query: "NOTE",
            kind: App,
            top: "Notepad",
            top3: Some(&["Notepad", "Sticky Notes", "OneNote"]),
        },
        Case {
            query: " note",
            kind: App,
            top: "Notepad",
            top3: Some(&["Notepad", "Sticky Notes", "OneNote"]),
        },
        Case {
            query: "note ",
            kind: App,
            top: "Notepad",
            top3: Some(&["Notepad", "Sticky Notes", "OneNote"]),
        },
        Case {
            query: "sticky",
            kind: App,
            top: "Sticky Notes",
            top3: None,
        },
        Case {
            query: "vis",
            kind: App,
            top: "Visual Studio 2022",
            top3: Some(&["Visual Studio 2022", "Visual Studio Code", "Search the web for “vis”"]),
        },
        Case {
            query: "visual",
            kind: App,
            top: "Visual Studio 2022",
            top3: Some(&[
                "Visual Studio 2022",
                "Visual Studio Code",
                "Search the web for “visual”",
            ]),
        },
        Case {
            query: "term",
            kind: App,
            top: "Windows Terminal",
            top3: None,
        },
        Case {
            query: "terminal",
            kind: App,
            top: "Windows Terminal",
            top3: None,
        },
        Case {
            query: "chrome",
            kind: App,
            top: "Google Chrome",
            top3: None,
        },
        Case {
            query: "edge",
            kind: App,
            top: "Microsoft Edge",
            top3: None,
        },
        Case {
            query: "calc",
            kind: App,
            top: "Calculator",
            top3: None,
        },
        // Program names and aliases.
        Case {
            query: "cmd",
            kind: App,
            top: "Command Prompt",
            top3: None,
        },
        Case {
            query: "taskmgr",
            kind: App,
            top: "Task Manager",
            top3: None,
        },
        Case {
            query: "regedit",
            kind: App,
            top: "Registry Editor",
            top3: None,
        },
        Case {
            query: "explorer",
            kind: App,
            top: "File Explorer",
            top3: None,
        },
        Case {
            query: "pwsh",
            kind: App,
            top: "PowerShell 7",
            top3: None,
        },
        Case {
            query: "7zfm",
            kind: App,
            top: "7-Zip File Manager",
            top3: None,
        },
        // Acronyms.
        Case {
            query: "vsc",
            kind: App,
            top: "Visual Studio Code",
            top3: None,
        },
        Case {
            query: "vs",
            kind: App,
            top: "Visual Studio 2022",
            top3: Some(&["Visual Studio 2022", "Visual Studio Code", "Search the web for “vs”"]),
        },
        Case {
            query: "obs studio",
            kind: App,
            top: "OBS Studio",
            top3: None,
        },
        // One-letter deletion typos that the fuzzy matcher accepts.
        Case {
            query: "notpad",
            kind: App,
            top: "Notepad",
            top3: None,
        },
        Case {
            query: "spotfy",
            kind: App,
            top: "Spotify",
            top3: None,
        },
        Case {
            query: "chrom",
            kind: App,
            top: "Google Chrome",
            top3: None,
        },
        Case {
            query: "slak",
            kind: App,
            top: "Slack",
            top3: None,
        },
        // Multi-word queries in either order.
        Case {
            query: "visual code",
            kind: App,
            top: "Visual Studio Code",
            top3: None,
        },
        Case {
            query: "code visual",
            kind: App,
            top: "Visual Studio Code",
            top3: None,
        },
        Case {
            query: "powershell",
            kind: App,
            top: "PowerShell",
            top3: Some(&["PowerShell", "PowerShell 7", "Windows PowerShell ISE"]),
        },
        // fzf-style operators.
        Case {
            query: "^vis",
            kind: App,
            top: "Visual Studio 2022",
            top3: Some(&["Visual Studio 2022", "Visual Studio Code", "Search the web for “^vis”"]),
        },
        Case {
            query: "terminal$",
            kind: App,
            top: "Windows Terminal",
            top3: None,
        },
        Case {
            query: "'note",
            kind: App,
            top: "Notepad",
            top3: Some(&["Notepad", "Sticky Notes", "OneNote"]),
        },
        Case {
            query: "!edge",
            kind: App,
            top: "Mail",
            top3: Some(&["Mail", "Maps", "Word"]),
        },
        Case {
            query: "^note",
            kind: App,
            top: "Notepad",
            top3: None,
        },
        Case {
            query: "code$",
            kind: App,
            top: "Visual Studio Code",
            top3: None,
        },
        // Shell, calculator, URLs, windows and bangs.
        Case {
            query: "> ipconfig",
            kind: Shell,
            top: "ipconfig",
            top3: None,
        },
        Case {
            query: "sqrt(2) * 10",
            kind: Calc,
            top: "14.142135623731",
            top3: None,
        },
        Case {
            query: "https://github.com",
            kind: Url,
            top: "https://github.com",
            top3: None,
        },
        Case {
            query: "www.github.com",
            kind: Url,
            top: "https://www.github.com",
            top3: None,
        },
        Case {
            query: "w code",
            kind: Command,
            top: "README.md - runner - Visual Studio Code",
            top3: None,
        },
        Case {
            query: "!yt cats",
            kind: Bang,
            top: "Search YouTube for “cats”",
            top3: None,
        },
        Case {
            query: "cats !yt",
            kind: Bang,
            top: "Search YouTube for “cats”",
            top3: None,
        },
        Case {
            query: "!yt",
            kind: Bang,
            top: "Open YouTube",
            top3: None,
        },
        Case {
            query: "cats !w",
            kind: Bang,
            top: "Search Wikipedia for “cats”",
            top3: None,
        },
        // Setting commands.
        Case {
            query: "wifi off",
            kind: Command,
            top: "Turn Wi-Fi off",
            top3: Some(&["Turn Wi-Fi off", "Wi-Fi settings", "Search the web for “wifi off”"]),
        },
        Case {
            query: "bt",
            kind: Command,
            top: "Bluetooth · Off",
            top3: Some(&["Bluetooth · Off", "Bluetooth settings", "Search the web for “bt”"]),
        },
        Case {
            query: "vol 40",
            kind: Command,
            top: "Set volume to 40%",
            top3: None,
        },
        Case {
            query: "mute",
            kind: Command,
            top: "Mute",
            top3: None,
        },
        Case {
            query: "dark mode",
            kind: Command,
            top: "Switch to light mode",
            top3: Some(&["Switch to light mode", "Colors", "Search the web for “dark mode”"]),
        },
    ];

    let apps = fake_apps();
    let state = ready_state();
    let config = Config::default();
    let history = History::default();
    let mut searcher = Searcher::new();
    for case in cases {
        let query = case.query;
        let results = launcher_results(&mut searcher, query, &apps, &state, &config, &history);
        let first = results.first().unwrap_or_else(|| panic!("no results for {query:?}"));
        assert_eq!(
            (first.kind, first.title.as_str()),
            (case.kind, case.top),
            "top result for {query:?}; got {:?}",
            titles(&results)
        );
        if let Some(expected) = case.top3 {
            let actual = titles(&results);
            assert!(actual.len() >= 3, "{query:?}: fewer than 3 results: {actual:?}");
            assert_eq!(&actual[..3], expected, "top 3 for {query:?}");
        }
    }
}

#[test]
fn special_results_carry_expected_actions() {
    let apps = fake_apps();
    let state = ready_state();
    let config = Config::default();
    let history = History::default();
    let mut searcher = Searcher::new();
    let mut search = |query| launcher_results(&mut searcher, query, &apps, &state, &config, &history);

    let shell = search("> ipconfig");
    assert_eq!(shell.len(), 1);
    assert_eq!(shell[0].kind, Kind::Shell);
    assert_eq!(shell[0].subtitle, "Command Prompt · Tab to run as administrator");
    assert_eq!(
        shell[0].action,
        Action::Shell {
            command: "ipconfig".into(),
            admin: false,
        }
    );

    let calc = search("sqrt(2) * 10");
    assert_eq!(calc[0].kind, Kind::Calc);
    assert_eq!(calc[0].subtitle, "sqrt(2) * 10 · Enter to copy");
    assert_eq!(calc[0].action, Action::Copy("14.142135623731".into()));

    let url = search("https://github.com");
    assert_eq!(url[0].kind, Kind::Url);
    assert_eq!(url[0].subtitle, "Open in browser");
    assert_eq!(url[0].action, Action::Open("https://github.com".into()));

    let bang = search("!yt cats");
    assert_eq!(bang.len(), 1);
    assert_eq!(bang[0].kind, Kind::Bang);
    assert_eq!(bang[0].subtitle, "!yt · www.youtube.com");
    assert_eq!(
        bang[0].action,
        Action::Open("https://www.youtube.com/results?search_query=cats".into())
    );
    let alone = search("!yt");
    assert_eq!(alone[0].enter_label(), "Open");
    assert!(alone.len() > 1 && alone.iter().all(|r| r.kind == Kind::Bang));

    let wifi_off = search("wifi off");
    assert_eq!(wifi_off[0].action, Action::Command(Command::WifiPower(false)));
    let bt = search("bt");
    assert_eq!(bt[0].action, Action::Command(Command::BluetoothPower(true)));
    let vol = search("vol 40");
    assert_eq!(vol[0].action, Action::Command(Command::Volume(40)));
    let mute = search("mute");
    assert_eq!(mute[0].action, Action::Command(Command::Mute(true)));
    let dark = search("dark mode");
    assert_eq!(dark[0].action, Action::Command(Command::LightMode(true)));

    let window = search("w code");
    assert_eq!(window.len(), 1);
    assert_eq!(window[0].subtitle, "Code");
    assert_eq!(window[0].icon.as_deref(), Some(r"exe:c:\apps\code.exe"));
    assert_eq!(window[0].action, Action::Command(Command::FocusWindow(1)));
}

#[test]
fn file_only_query_has_no_launcher_results_and_scopes_to_files() {
    let apps = fake_apps();
    let state = ready_state();
    let config = Config::default();
    let history = History::default();
    let mut searcher = Searcher::new();
    for query in ["?invoice", "? invoice"] {
        let results = launcher_results(&mut searcher, query, &apps, &state, &config, &history);
        assert!(results.is_empty(), "{query:?}: {:?}", titles(&results));
        assert_eq!(
            FileScope::of(query, &results, &config.bangs),
            FileScope::Only("invoice")
        );
    }
    let results = launcher_results(&mut searcher, "?", &apps, &state, &config, &history);
    assert!(results.is_empty());
    assert_eq!(FileScope::of("?", &results, &config.bangs), FileScope::None);
}

#[test]
fn typing_and_backspacing_match_fresh_prefixes() {
    let queries = [
        "Notepad",
        "Sticky Notes",
        "Visual Studio Code",
        "Visual Studio 2022",
        "Command Prompt",
        "Windows Terminal",
        "Task Manager",
        "Registry Editor",
        "Microsoft Edge",
        "Google Chrome",
        "Firefox",
        "Spotify",
        "Slack",
        "Discord",
        "Steam",
        "File Explorer",
        "Settings",
        "Calculator",
        "Paint",
        "Photos",
        "PowerShell 7",
        "Outlook",
        "OneNote",
        "Microsoft Teams",
        "Zoom",
        "OBS Studio",
        "VLC media player",
        "7-Zip File Manager",
        "Notion",
        "Obsidian",
        "Figma",
        "GitHub Desktop",
        "note",
        "NOTE",
        " note",
        "note ",
        "sticky",
        "vis",
        "visual",
        "term",
        "terminal",
        "chrome",
        "edge",
        "calc",
        "cmd",
        "taskmgr",
        "regedit",
        "explorer",
        "pwsh",
        "7zfm",
        "vsc",
        "vs",
        "obs",
        "obs studio",
        "notpad",
        "spotfy",
        "chrom",
        "slak",
        "notepda",
        "discrod",
        "visual code",
        "code visual",
        "powershell",
        "term$",
        "^vis",
        "terminal$",
        "'note",
        "!edge",
        "^note",
        "code$",
        "> ipconfig",
        "sqrt(2) * 10",
        "https://github.com",
        "www.github.com",
        "github.com",
        "w code",
        "!yt cats",
        "cats !yt",
        "!yt",
        "cats !w",
        "wifi off",
        "bt",
        "vol 40",
        "mute",
        "dark mode",
        "?invoice",
        "? invoice",
    ];
    let apps = fake_apps();
    let state = ready_state();
    let config = Config::default();
    let history = History::default();
    for query in queries {
        let chars: Vec<char> = query.chars().collect();
        let prefix = |n: usize| -> String { chars[..n].iter().collect() };
        let mut typing = Searcher::new();
        let forward: Vec<_> = (0..=chars.len())
            .map(|n| {
                let p = prefix(n);
                signature(&launcher_results(&mut typing, &p, &apps, &state, &config, &history))
            })
            .collect();
        let mut backspacing = Searcher::new();
        let mut backward = vec![Vec::new(); chars.len() + 1];
        for n in (0..=chars.len()).rev() {
            let p = prefix(n);
            backward[n] = signature(&launcher_results(
                &mut backspacing,
                &p,
                &apps,
                &state,
                &config,
                &history,
            ));
        }
        for n in 0..=chars.len() {
            let p = prefix(n);
            let mut fresh = Searcher::new();
            let fresh = signature(&launcher_results(&mut fresh, &p, &apps, &state, &config, &history));
            assert_eq!(fresh, forward[n], "typing {query:?} to prefix {p:?}");
            assert_eq!(fresh, backward[n], "backspacing {query:?} to prefix {p:?}");
        }
    }
}

#[test]
fn bare_domain_is_a_url() {
    let apps = fake_apps();
    let state = ready_state();
    let config = Config::default();
    let history = History::default();
    let mut searcher = Searcher::new();
    for query in ["github.com", "docs.example-site.org/path/to/file.pdf"] {
        let items = launcher_results(&mut searcher, query, &apps, &state, &config, &history);
        let url = format!("https://{query}");
        assert_eq!(items[0].kind, Kind::Url, "{query}");
        assert_eq!(items[0].title, url);
        assert_eq!(items[0].action, Action::Open(url));
        assert!(items.iter().any(|item| item.kind == Kind::Web));
    }
    for query in [
        "sqrt(2)*10",
        "3.14",
        "notes.txt",
        "report.PDF",
        "git hub.com",
        "a..com",
        "bad-.com",
        "lib.rs",
        "main.go",
        "setup.sh",
    ] {
        let items = launcher_results(&mut searcher, query, &apps, &state, &config, &history);
        assert!(items.iter().all(|item| item.kind != Kind::Url), "{query}");
        assert!(items.iter().any(|item| item.kind == Kind::Web));
    }
}

#[test]
fn obs_acronym_prefers_obs_studio() {
    let results = query_titles("obs");
    assert_eq!(results[0], "OBS Studio", "titles: {results:?}");
}

#[test]
fn terminal_suffix_finds_windows_terminal() {
    let results = query_titles("terminal$");
    assert_eq!(results[0], "Windows Terminal", "titles: {results:?}");
    let results = query_titles("pad$");
    assert_eq!(results[0], "Notepad", "titles: {results:?}");
}

#[test]
fn transposed_typo_finds_discord() {
    let results = query_titles("discrod");
    assert_eq!(results[0], "Discord", "titles: {results:?}");
}

#[test]
fn transposed_typo_finds_notepad() {
    let results = query_titles("notepda");
    assert_eq!(results[0], "Notepad", "titles: {results:?}");
}

#[test]
fn term_does_not_match_character_map() {
    let results = query_titles("term");
    assert_eq!(
        results
            .iter()
            .map(String::as_str)
            .take_while(|t| *t != "Search the web for “term”")
            .collect::<Vec<_>>(),
        ["Windows Terminal"],
        "titles: {results:?}"
    );
}

#[test]
fn steam_does_not_match_microsoft_teams() {
    let results = query_titles("steam");
    assert_eq!(
        results
            .iter()
            .map(String::as_str)
            .take_while(|t| *t != "Search the web for “steam”")
            .collect::<Vec<_>>(),
        ["Steam"],
        "titles: {results:?}"
    );
}

#[test]
fn vlc_does_not_match_visual_studio_code() {
    let results = query_titles("vlc");
    assert_eq!(
        results
            .iter()
            .map(String::as_str)
            .take_while(|t| *t != "Search the web for “vlc”")
            .collect::<Vec<_>>(),
        ["VLC media player"],
        "titles: {results:?}"
    );
}
