<p align="center">
  <img src="assets/icon.png" width="96" height="96" alt="Wisp logo">
</p>

<h1 align="center">Wisp</h1>

<p align="center">
  <b>A fast, lean, opinionated dock and launcher for Windows, in one 5.2 MB program.</b>
</p>

<p align="center">
  <a href="https://sumirseth.github.io/wisp/"><img src="https://img.shields.io/badge/website-sumirseth.github.io%2Fwisp-0891b2?style=flat-square" alt="Website"></a>
  <a href="https://sumirseth.github.io/wisp/plugins.html"><img src="https://img.shields.io/badge/plugins-browse-0891b2?style=flat-square" alt="Plugins"></a>
  <a href="https://github.com/SumirSeth/wisp/releases/latest"><img src="https://img.shields.io/github/v/release/SumirSeth/wisp?style=flat-square&color=0891b2" alt="Latest release"></a>
  <a href="https://github.com/SumirSeth/wisp/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/SumirSeth/wisp/ci.yml?branch=main&style=flat-square" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/SumirSeth/wisp?style=flat-square" alt="MIT license"></a>
  <img src="https://img.shields.io/badge/platform-Windows%2011-0078d4?style=flat-square" alt="Windows 11">
</p>

<p align="center">
  <img src="assets/dock-to-launcher.webp" width="880" alt="The dock grows into the launcher, finds an app and turns back into the dock">
</p>

Wisp replaces the Windows taskbar with a dock. Press <kbd>Alt</kbd>+<kbd>Space</kbd> and the dock grows into a launcher: type to open an app, a file, a window, a setting or a web search, with bangs such as `!yt cats`.

Wisp is opinionated: the dock and the launcher are one window, the keyboard comes first, and a feature ships only if Wisp stays fast. The 5.2 MB holds a dock, a launcher, the Now panel, file search, a calculator, 10,875 bangs and file previews. Wisp is written in Rust and needs no .NET, Visual C++ runtime, web view or PowerToys.

## Features

### Dock

<p align="center">
  <img src="assets/dock-dark.webp" width="880" alt="The dock with the clock, apps, a playing song, a CPU graph, notes and status icons, in the dark theme">
  <img src="assets/dock-light.webp" width="880" alt="The dock with the clock, apps, a playing song, a CPU graph, notes and status icons, in the light theme">
</p>

- Grows into the launcher and the Now panel.
- Hides until the pointer reaches its edge, hides only when a window overlaps it, or stays visible and keeps maximized windows clear of it. It sits on the bottom, left or right edge.
- Stays readable over any wallpaper or window, at any transparency.
- Drag apps and whole sections, such as the tray, the status icons and the clock, into any order.
- Shows sound, battery, Wi-Fi and Bluetooth in one group, or as separate icons.
- Scroll over sound to change the volume or elsewhere on the dock to switch virtual desktops.
- Hover the clock to see this month's calendar and the time in other cities.
- Highlights apps that need attention and background UAC prompts, and slides a hidden dock into view.

### Launcher

<p align="center">
  <img src="assets/launcher-dark.webp" width="49%" alt="The launcher finding Calculator, Calendar and Camera, in the dark theme">
  <img src="assets/launcher-light.webp" width="49%" alt="The launcher finding Calculator, Calendar and Camera, in the light theme">
</p>

- Finds apps, files and open windows. With [Everything](https://www.voidtools.com/) running, it finds files on every drive.
- Calculates, runs commands and shows the time in any city.
- Turns Wi-Fi, Bluetooth, Night Light and dark mode on or off, and controls volume, audio output, media and power.
- Minimizes, maximizes or keeps on top the window you opened it over.
- <kbd>Ctrl</kbd>+<kbd>Y</kbd> previews the selected file in [qlite](https://github.com/DavidMoffatt-web/qlite) or QuickLook. Drag a result into another app to use it there.
- Opens with the Windows key instead of Start, if you turn that on.

### Now

<p align="center">
  <img src="assets/now-dark.webp" width="49%" alt="The Now panel with Wi-Fi, Bluetooth, the playing song, brightness and volume, in the dark theme">
  <img src="assets/now-light.webp" width="49%" alt="The Now panel with Wi-Fi, Bluetooth, the playing song, brightness and volume, in the light theme">
</p>

**Now** shows Wi-Fi networks, Bluetooth devices, brightness, volume for each app, what's playing and power controls in one panel.

### Appearance and settings

- Light or dark theme, acrylic, mica or solid backdrop, your own colors, icon size and transparency.
- Settings has search: press <kbd>/</kbd> to find a setting and change it in place.
- Install Wisp for your account, or use it without installing.
- Show the dock and the launcher, or only the launcher beside the Windows taskbar.

### Plugins

<p align="center">
  <img src="assets/plugins-dark.webp" width="49%" alt="Plugins to add in Settings, in the dark theme">
  <img src="assets/plugins-light.webp" width="49%" alt="Plugins to add in Settings, in the light theme">
</p>

Plugins live in their own repository, [**wisp-plugins**](https://github.com/SumirSeth/wisp-plugins). Add them from **Settings → Plugins**. Each one is off until you add it. Their programs run outside Wisp, so one that crashes doesn't take the dock with it.

| Plugin | What it adds |
| --- | --- |
| Media | What's playing, with art and controls |
| Quick Notes | Notes you type in the launcher and see in the dock |
| System Monitor | CPU and memory, live in the dock |
| Focus Timer | A countdown on the clock |
| Tray List | Hidden tray icons as a list, with their names |
| Labelled Icons | A button with its title for each window |

To write your own, follow the [plugin guide](https://github.com/SumirSeth/wisp-plugins/blob/main/BUILDING.md), then [submit it](https://github.com/SumirSeth/wisp-plugins/blob/main/CONTRIBUTING.md).

## Install

1. Download Wisp from the [website](https://sumirseth.github.io/wisp/), or download `wisp-vX.Y.Z-x86_64.exe` from the [latest release](https://github.com/SumirSeth/wisp/releases/latest).
2. Open the download and select **Install**. Wisp installs for your account and opens setup. To keep Wisp where it is, select **Use without installing**.

To update, open Wisp Settings, select **Check for updates** under **General**, then **Install and restart**. To uninstall, open **Settings → Apps** in Windows.

> [!NOTE]
> Wisp is not code-signed and installs for your account without administrator rights. If SmartScreen warns you, select **More info → Run anyway**. If Windows then cannot open the file, extract the ZIP first or select **Unblock** in the file's **Properties**.

> [!NOTE]
> PowerToys Run also uses <kbd>Alt</kbd>+<kbd>Space</kbd>. Turn it off, or change Wisp's shortcut.

## Usage

### Launcher

Apps you opened recently rank higher. With the box empty, the launcher shows them.

| Type | To |
| --- | --- |
| `code` | Find apps, then files. `vsc` finds Visual Studio Code. |
| `cmd` · `taskmgr` · `regedit` | Find Windows tools by program name, in any Windows language |
| `?invoice` | Find files only |
| `^vis` · `pad$` · `'note` · `!edge` | Match the start · the end · exactly · exclude |
| `!yt cats` · `cats !w` | Search a site with a bang, anywhere in the query. `!yt` alone opens the site. |
| `w code` | Switch to an open window |
| `sqrt(2) * 10` | Calculate. <kbd>Enter</kbd> copies the result. |
| `> ipconfig` | Run a command in Command Prompt |
| `wifi off` · `bt` · `vol 40` · `mute` | Change a setting. <kbd>Tab</kbd> lists networks, devices or outputs. |
| `night light` · `night light off` | Turn Night Light on or off |
| `theme` · `dark mode` · `light mode` | Switch Windows and apps between dark and light mode |
| `minimize` · `maximize` · `restore` · `close window` · `always on top` | Control the window you opened the launcher over |
| `play` · `pause` · `next` | Control media |
| `lock` · `sleep` · `hibernate` · `restart` · `shut down` | Lock or power off. Hibernate appears when Windows allows it. Some ask for a second <kbd>Enter</kbd>. |
| `time tokyo` · `date` | Copy a time or the date |
| `display` · `colors` · … | Open that Windows Settings page |
| `now` · `sound` | Open the status and audio panels |
| `wisp` · `settings` | Open Wisp's Settings |
| `quit` | Quit Wisp |
| Anything else | Search the web |

| Key | To |
| --- | --- |
| <kbd>Alt</kbd>+<kbd>Space</kbd> | Show or hide the launcher |
| <kbd>Enter</kbd> | Open the selected result |
| <kbd>Tab</kbd> or right-click a result | Show more actions, such as **Run as administrator** |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Enter</kbd> | Run as administrator |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>E</kbd> | Show in File Explorer |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>C</kbd> | Copy the path |
| <kbd>Ctrl</kbd>+<kbd>Y</kbd> | Preview the selected file or folder in [qlite](https://github.com/DavidMoffatt-web/qlite) or QuickLook. Start an installed previewer if needed. |
| <kbd>Esc</kbd> | Close |

To pin an app, select its result, press <kbd>Tab</kbd>, then choose **Pin to dock**.

Drag a result out of the launcher to drop it elsewhere: a file into a chat or a folder, an app onto the desktop, text into a text box.

To open Wisp with the Windows key, turn on **Use Win key** in Settings. It replaces your shortcut. Windows shortcuts such as <kbd>Win</kbd>+<kbd>E</kbd> still work. While an elevated app is in front, the key may open Start.

### Now

Type `now`, or click the status icons in the dock. **Now** has tiles for Wi-Fi, Bluetooth, Night light, Dark mode, Mute and Power saver beside what's playing, with time and battery above and brightness and volume below. The footer has Lock, Sleep, Restart, Shut down and Settings.

Click a Wi-Fi or Bluetooth tile to turn it on or off. Its **›** lists networks or devices. The output name beside volume opens **Sound**, with outputs and app volumes. Press <kbd>Esc</kbd> to go back.

Type `wifi` or `bluetooth` to go straight to a list.

### Dock

With a new config, the dock stays visible until a window overlaps it. Move the pointer to the screen edge to show it again. In Settings:

- **Keep the dock visible** keeps it on screen. Maximized windows stop clear of it.
- **Hide only when windows overlap** keeps it shown on an empty desktop.
- **Show over fullscreen apps** lets its edge reveal it over fullscreen apps. Exclusive fullscreen games may still block it.
- **Edge** puts it on the bottom, left or right. Down a side it becomes a column, its clock shows only the time, and the launcher opens beside it.

| Do this | To |
| --- | --- |
| Click an app | Switch to it, or start it if it is pinned and closed |
| Click the app in front | Minimize it |
| Middle-click an app | Open a new window of it |
| Hover an app | See previews of its windows. Click one to switch to it, middle-click to close it. |
| Right-click an app | Pin or unpin it, minimize or close its windows, or open its Jump List |
| Right-click the search button | Open the menu that <kbd>Win</kbd>+<kbd>X</kbd> or a right-click on Start opens |
| <kbd>Win</kbd>+<kbd>1</kbd> to <kbd>Win</kbd>+<kbd>0</kbd> | Open or switch to the first ten apps. Add <kbd>Shift</kbd> for a new window. |
| Drag an app sideways | Rearrange it; drop among pins to pin it, or among running apps to unpin it |
| Drag the search button, a gap beside the apps, **⌄**, a status icon or the clock | Move that whole section |
| Press and hold any item, then drag | Lift it and move it |
| Click a tray icon | Use it as you would on the taskbar |
| Click **⌄** | Show the hidden tray icons |
| Right-click **⌄** | Show the taskbar, or open taskbar settings |
| Click a status icon | Open Now |
| Scroll over sound | Change the volume by 2% a notch |
| Right-click a status icon | Open its Windows settings page |
| Click the clock | Open notifications and the calendar |
| Hover the clock | See this month's calendar and the cities in `clock_zones` |
| Scroll anywhere else | Switch virtual desktops |
| <kbd>Shift</kbd>+scroll | Scroll through the apps |

Pinned apps sit before running apps. Up to five tray icons show in the dock: the ones turned on in Windows Settings, under **Personalization > Taskbar > Other system tray icons**. The rest are behind **⌄**.

Sound, battery, Wi-Fi and Bluetooth sit in one group. On a wired connection, the Wi-Fi icon shows Ethernet. In Settings, under **Status**, give any of them its own icon or hide it.

If Wisp quits or crashes, the taskbar comes back with every tray icon.

## Configuration

Type `settings` in the launcher, or edit `%APPDATA%\wisp\config.toml`. Wisp's tray icon also has **Settings**, **Rescan apps**, **Start with Windows** and **Quit**.

The standalone installer turns on **Start with Windows** for new users.

| Setting | Default | What it does |
| --- | --- | --- |
| `hotkey` | `"Alt+Space"` | Shows or hides the launcher |
| `win_key` | `false` | Tap the Windows key alone to open Wisp instead of Start. Replaces `hotkey` while on. |
| `win_number_keys` | `true` | Win+1 through Win+0 open the first ten dock apps. Add Shift for a new window. |
| `max_results` | `8` | Results visible at once |
| `theme` | `"system"` | `"system"`, `"dark"` or `"light"` |
| `backdrop` | `"acrylic"` | `"acrylic"`, `"mica"` or `"solid"` |
| `transparency` | `75` | How much of acrylic or mica shows through, from 0 to 100 |
| `highlight_color` | `""` | The selection color, as `"#RRGGBB"`. Empty uses the Windows accent. |
| `position` | `"bottom"` | `"bottom"` grows the launcher from the dock; `"center"` opens it in the middle |
| `show_recent` | `true` | Shows recent apps when the box is empty |
| `clear_search` | `false` | Starts with an empty box after you open a result |
| `search_url` | Google | Web search URL. `{query}` is replaced by your search. Settings lists common search engines. |
| `[[bangs]]` | none | Your own bangs, in the format of [Kagi's list](https://github.com/kagisearch/bangs): `t` is the trigger, `ts` more triggers, `s` the site's name and `u` the URL with `{{{s}}}` for your search. They take priority over the 10,875 built-in bangs from Kagi's open list. Its site searches, such as `!4chan`, use `search_url`. |
| `file_search` | `true` | Searches file names |
| `file_search_everything` | `true` | Uses [Everything](https://www.voidtools.com/) when it's running, on every drive. Otherwise the Windows Search index. |
| `file_search_exclude` | `["node_modules", …]` | Folder names file search skips. Names that start with a dot are always skipped. |
| `check_for_updates` | `true` | Checks daily for new stable releases, except on metered connections |
| `hide_taskbar` | `true` | Hides the Windows taskbar while Wisp runs |
| `dock` | `true` | Shows the dock |
| `dock_autohide` | `true` | Lets the dock hide. Move the pointer to its edge to show it. |
| `dock_dodge_windows` | `true` | With autohide on, stays visible until a window overlaps the dock |
| `dock_over_fullscreen` | `false` | Lets the dock's edge reveal it over fullscreen apps |
| `dock_margin` | `9` | The gap between the dock and its edge, 0 to 24 DIP |
| `dock_screen` | `"pointer"` | `"pointer"` follows the pointer, `"main"` is the main screen, or a screen chosen in Settings |
| `dock_edge` | `"bottom"` | `"bottom"`, `"left"` or `"right"` |
| `clock_zones` | `[]` | Cities whose time the clock's card shows, such as `["New York", "Tokyo"]` |
| `dock_search_button` | `true` | Shows the search button at the start of the dock |
| `window_list` | `"thumbnails"` | What hovering an app shows: `"thumbnails"` for previews, `"multiple"` for titles when it has several windows, `"always"` for titles, or `"off"` |
| `dock_icon_size` | `32` | App icon size in the dock, 24–40 DIP |
| `dock_order` | `["clock", "launcher", "apps", "tray", "status", "sound", "battery", "wifi", "bluetooth"]` | Sections from left to right |
| `dock_status_group` | `["sound", "battery", "wifi", "bluetooth"]` | Items in the status group |
| `dock_status_icons` | `[]` | Items with their own icon. Items in neither list are hidden. |
| `dock_color` | `""` | The color of the dock and the launcher, as `"#RRGGBB"` or `"#RRGGBBAA"`. Empty uses the theme's colors. |

To add your own panel, put a TOML file in `%APPDATA%\wisp\surfaces`. See [`src/surface/now.toml`](src/surface/now.toml) for an example.

## Speed

Wisp against PowerToys Run 0.94 on the same PC, median of 30 runs:

| | Wisp | PowerToys Run |
| --- | --- | --- |
| Typing → first results | **14 ms** | 200 ms |
| Shortcut → launcher drawn | **18 ms** | 30 ms |
| Memory | **25 MB** | 302 MB |
| Size on disk | **5.2 MB** | 794 MB |

The dock grows into the launcher in 155 ms. A hidden dock uses almost no CPU. [`bench/`](bench) has the method and full results.

## How it works

- **Tray icons:** Wisp creates its own hidden `Shell_TrayWnd`, which apps find first. Wisp copies each icon and passes the message on to Explorer.
- **One window:** the dock and the launcher are the same window, so the dock can grow into the launcher.
- **Blur:** Windows turns off blur for inactive windows. The dock is never active, so it uses an older blur API that stays on.
- **Drawing:** Direct2D draws in software. At this size it is fast and saves about 30 MB.
- **Apps:** Wisp reads `shell:AppsFolder`, the same list Start uses.
- **Files:** Wisp asks Everything over window messages when it's running, and the Windows Search index otherwise, on a worker thread.

## Build from source

Install [Rust](https://rustup.rs) and the Windows SDK, then:

```sh
git clone https://github.com/SumirSeth/wisp
cd wisp
cargo build --release --workspace
```

To try your changes without touching your installed Wisp, run `scripts\install-nightly.ps1`. It installs **Wisp Nightly** with its own folder, config and shortcut (<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Space</kbd>).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org).

- Committers and approvers: [@SumirSeth](https://github.com/SumirSeth).
- Reviewers: [@SumirSeth](https://github.com/SumirSeth) reviews every pull request from other [contributors](https://github.com/SumirSeth/wisp/graphs/contributors).

Releases are built from this repository by GitHub Actions, and each one is approved before it's signed.

## Privacy

Wisp sends nothing about you or your PC. It connects to the internet only to:

- Check GitHub for a new release once a day. Turn this off in Settings, under Updates.
- Download an update when you select **Install and restart**.
- Connect to Wi-Fi networks and Bluetooth devices you pick.
- Open web searches and links you choose, in your browser.

## License

[MIT](LICENSE) © Sumir Seth
