# Changelog

User-facing changes in each release. Each release on GitHub lists these notes and its pull requests.

## Unreleased

## 1.0.0 - 2026-12-29

### New

- Plugins add to the dock, the launcher and Now. **Settings → Plugins** lists them with pictures, installs them and keeps them up to date. All of them are off until you add them. (#226)
  - **Media** shows what's playing. Click the cover to play or pause, and drag it sideways to skip tracks. (#71)
  - **Quick Notes** saves a note from the launcher and shows it in the dock.
  - **System Monitor** shows CPU and memory in the dock.
  - **Focus Timer** counts down on the clock. It replaces the built-in timer.
  - **Tray List** shows hidden tray icons as a list with their names. (#195, suggested by @wdhairyaa)
  - **Labelled Icons** gives each window its own button with its title. (#156, suggested by @the-phuctran)
- Anyone can write a plugin and submit it to [wisp-plugins](https://github.com/SumirSeth/wisp-plugins/blob/main/CONTRIBUTING.md), which lists it in Wisp for everyone. The [guide](https://github.com/SumirSeth/wisp-plugins/blob/main/BUILDING.md) starts from a working example. (#226)
- Setup asks whether to show the dock and the launcher, or only the launcher. The same choice is under **Settings → General**. **Launcher only** also brings back the Windows taskbar. (#193, suggested by @IORT-DOIT)
- Choose a search engine under **Settings → Launcher**: Google, Bing, DuckDuckGo, Brave, Kagi, Yandex, Baidu, or your own URL. (#193, suggested by @IORT-DOIT)
- Press and hold any dock item to lift it, then drag it to a new place in the dock. (#226)
- Windows shortcuts pinned to the dock keep their launch arguments. Edit them in the pin's Properties. (fixes #234, reported by @acheton)
- After a major update, Wisp shows what's new once. (#226)

### Changes

- Wisp has a new icon.
- New users get the clock at the start of the dock. Your own order stays as it is. (#226)
- The dock and the launcher stay readable at any transparency. They fit their glass to what is behind them, and a bright window nearby tints their edge. (#245)
- Animations across the dock and the launcher share one set of timings, follow your screen's refresh rate and keep their speed when they turn around. (#243, suggested by @Web-Zhaba)
- When an app, a song or anything else joins or leaves the dock, its place opens or closes and the rest slides along. A new song fades in over the last one. (#226)
- Settings scrolls smoothly, its switches slide and its pages fade in. (#226)
- Moving along the dock slides one tooltip or window list into the next, instead of flashing one per icon. (#243, suggested by @Web-Zhaba)
- The launcher's results scroll smoothly as one list, and the highlight glides between them. (#226)
- Wisp follows window moves only in the app in front and the ones beside the dock, once each, so moving the pointer wakes it less. (#226)
- When a track has no cover art, Now shows the icon of the app that plays it, including Yandex Music. (#242, reported by @Web-Zhaba)

### Fixes

- **Start with Windows** keeps working after you move or rename a portable copy. Open Wisp once from its new place. (#193)
- Wisp lists your paired Bluetooth devices again. Now connects and disconnects headphones and speakers, and shows the battery of connected devices. (fixes #265, reported by @Sgloda)

## 0.11.4 - 2026-12-25

### Fixes

- The pointer no longer stutters over maximized Chromium and Electron apps on a second screen while the dock auto-hides and the Windows taskbar is hidden. Wisp 0.11.3 could stop preventing it after a while. (#241, reported by @Web-Zhaba)

## 0.11.3 - 2026-12-23

### Fixes

- Moving the pointer and everything else on the PC no longer stutters while the dock auto-hides and the Windows taskbar is hidden. Wisp 0.11.2 and Windows kept changing the desktop size back and forth. The one-pixel gap for maximized apps is now only on second screens. (#260)

## 0.11.2 - 2026-12-23

### Changes

- Now's media tile shows the track's cover art. It names installed web apps by their site, such as Spotify, and browsers by name, instead of "App" or a profile code. (#246)
- App icons in the launcher and the dock are sharper when they are scaled down. (#246)
- New users start with **Hide only when windows overlap** on and **Transparency** at 75, and installing Wisp for the first time turns on **Start with Windows**. Your own settings stay as they are. (#258)
- In Now, the brightness slider spans its whole row. (#246)
- **Settings → About** also has **Check for updates**. (#233)

### Fixes

- Maximized apps leave a one-pixel gap at the dock edge when the Windows taskbar is hidden and the dock auto-hides, to prevent cursor stutter on mixed-refresh displays. (#251, fixes #241, reported by @Web-Zhaba)
- An auto-hidden dock no longer stays up when the pointer is on a screen below its own, such as after switching screen resolution. (#250, for #237, reported by @acheton)
- With **Hide only when windows overlap** on, the dock no longer gets stuck in front of windows until you restart Wisp. (#253, for #237, reported by @acheton)
- **Run as administrator** under another account no longer installs Wisp into that account. Wisp asks you to open it normally, which installs it for you without admin rights. (#249, for #236, reported by @oleua)
- WPF apps and installers, such as Discord's, no longer crash on startup while **Hide the taskbar** is on. (#240, by @Web-Zhaba, fixes #239)
- ProtonVPN's tray icon no longer appears and then disappears after you close and reopen ProtonVPN. (#247, fixes #235, reported by @RyoKokutou)
- The dock slides in when no window covers it any more, such as after switching desktops away from a full-screen app, instead of appearing at once. (#252)
- Search continues resizing from its current height when results change again, without extending the opening fade. (#218, by @lukas0711)
- Tapping the Windows key opens Wisp again after sleep, a display change, unlocking or an Explorer restart, instead of sometimes opening Start. (#248, #254, fixes #244, reported by @acheton)
- Now names media apps from the Microsoft Store by the app, not by part of its package name. (#254)
- The welcome page opens in front of other windows the first time Wisp starts. (#259)

## 0.11.1 - 2026-12-18

### New

- Set a **Dock lock shortcut** under **Settings → Dock** to keep the dock hidden, even at the screen edge. Press it again to bring the dock back. It is off until you set one. (#207, by @dogancemd)

### Changes

- Launcher search is faster and steadier. Each keystroke builds its results in about half the time, file results stay in place until new ones arrive, and a click opens only the result you pressed. (#229)
- Whole-word and initial-letter matches rank first, so `vsc` finds Visual Studio Code first. Matches with letters scattered across a name are dropped, and text such as `notes.txt` is no longer opened as a website. (#229)
- At high **Transparency**, the dark dock lets more of the wallpaper's brightness through, and the light dock stays light with readable dates and icons. (#230)

### Fixes

- Wisp no longer needs the Visual C++ runtime, so it starts on a fresh Windows install. The program is 0.14 MB larger. (#221)
- Number keys no longer open dock apps after you release Win. (#220, fixes #219, reported by @SorbetMango)
- A change to `config.toml` is no longer skipped when another program is still saving the file. (#224)
- The Settings footer shows "·" between the version and the update status, not "Â·". (#224)

## 0.11.0 - 2026-12-14

### New

- Open the download to install Wisp for your Windows account. Wisp appears in the Start menu and can be removed from Windows **Settings → Apps**. Choose **Use without installing** to keep it where it is, and install it later from Wisp's **Settings → General**. A Wisp you already use asks once after this update, and keeps its settings. Opening a newer download updates the installed Wisp. (#204, #206, #208, #211)
- Settings has dedicated Dock and Launcher pages, a new light and dark design, and a search field that lets you change matching settings in place. Press / to open it. Updates are under General. (#203)
- Right-click the dock's search button or an empty spot on the dock to open the Win+X menu beside the dock, with Device Manager, Terminal and the like. (#199, by @RayTrunk, fixes #183)
- Press Ctrl+Y in the launcher to preview the selected file or folder in [qlite](https://github.com/DavidMoffatt-web/qlite) or QuickLook. Wisp starts an installed previewer if needed. With qlite 0.1.9 or later, the launcher grows into the preview and back. qlite is a fast, light file previewer for Windows by @DavidMoffatt-web. (#196, fixes #186)
- A more compact dock. Apps sit closer together, with shorter dividers and a tighter status group. Side docks keep their spacing. The dock and launcher have a thin light border, brightest along the top. (#184)
- A focus timer on the dock clock. Scroll over the clock to add or remove 5 minutes. The countdown replaces the time, and the clock lights up when it ends. (#185)
- Rest the pointer on the clock to see this month's calendar and when the timer ends. Add cities to `clock_zones` to show their time there too. (#185)
- Bangs search a site from the launcher: type `!yt cats` or `cats !yt`. `!yt` alone opens YouTube, and typing `!g` lists the bangs that start with it. 10,875 bangs from Kagi's open list are built in; its site searches use your `search_url`. Add your own with `[[bangs]]` in the config, in Kagi's format; they win over the built-in ones. (#176, by @RayTrunk, fixes #95)

### Fixes

- Windows minimize to and restore from their own dock icon on any dock edge, including the bottom. Windows without a visible icon animate to the middle of the dock. (#201)
- Quitting, updating or installing Wisp while Settings is open takes a moment instead of about ten seconds. Installing from Settings no longer fails with "Wisp is still running". (#210)
- Web apps installed from a Chromium browser, such as Helium, show their own icon in the dock instead of the browser's, also right after you install one. (#198, fixes #194)
- Adjacent standalone status icons share a hover highlight and keep their percentages visible across gaps. Hovering the grouped icons leaves standalone percentages hidden unless they need attention. (#197, by @lukas0711)
- Settings comes to the foreground on the first click from Now. (#197, by @lukas0711)
- Wide file extensions such as AZW3 fit inside their launcher icons. (#197, by @lukas0711)
- The clock calendar stays open as you move the pointer to it and highlights the day under the pointer. (#197, by @lukas0711)
- Tray icons no longer disappear and come back every few seconds for minutes after Wisp starts. (#191, based on a fix by @zohaib-a-ahmed, fixes #189)
- Windows Search results no longer show the name or folder icon of the result above them. (#190)
- A double-click in the launcher opens an app once, not twice. (#190)
- Small touchpad scrolls add up in the launcher and dock instead of being lost. (#190)
- The launcher's opening animation follows Windows' reduced motion setting. (#190)
- Settings saves a slider when you pause or let go, and a text field when you press Enter or leave it. Rejected values show why. (#190)
- **Start with Windows** works for Scoop installs. (#190)
- Other Now actions no longer wait for a Wi-Fi scan. Config errors name the setting or line. (#190)

## 0.10.1 - 2026-12-10

### Fixes

- A dock that slides back in by itself, after you close or minimize a maximized app or switch virtual desktops, fits the apps it shows instead of keeping its old length. (#181, fixes #187)
- Wisp checks for updates again after a failed check, waking from sleep or reconnecting. The update notification can appear again if Windows missed it, and Settings shows the last check result. (#180)
- Updates replace a renamed portable Wisp executable in place, so existing shortcuts keep working. (#180)

## 0.10.0 - 2026-12-08

### New

- **Edge** in Settings, or `dock_edge` in the config, puts the dock along the bottom, left or right of the screen. Down a side it becomes a column with a compact clock, the launcher opens beside it, and windows on that screen animate to and from the dock when minimized or restored. (#142, by @frypan05, fixes #85)
- Win+1 through Win+0 open or switch to the first ten dock apps, as on the taskbar, and Win+Shift+number starts a new instance. To turn it off, use **Use Win+number for dock apps** in Settings. (#178, fixes #171)
- A background UAC prompt, or a window asking for attention, lights up its app in the dock and slides an auto-hidden dock into view until you get to it. UAC prompts show the Windows security shield. (#175, by @waylaidwanderer, fixes #164)
- Right-click an app in the dock for **Minimize window** or **Minimize all windows**. (#162, by @waylaidwanderer)
- **Clear search after opening** in Settings starts the launcher with an empty search box after you open a result. It's off by default. (#144)
- **Show over fullscreen apps** in Settings. It's off by default, so the dock no longer comes up over fullscreen games and videos. (#155)
- Dock items animate as they appear, move and leave. The notification flyout bounces, and window previews rise and fade in. (#154, by @JulienMaille)
- The dock morphs into the launcher and Now with a quicker start and a softer landing, and does less work for each frame.
- A new look for Search, Now and the dock: violet-grey surfaces, the Windows accent for selection and toggles, and keycaps for shortcuts. (#157, by @lukas0711)
- **Transparency** in Settings sets how much of Acrylic or Mica shows through. The dock and launcher blur the windows behind them, also while the dock morphs into the launcher. (#157, by @lukas0711, fixes #147)
- **Highlight color** in Settings, or `highlight_color` in the config, sets the selection color: the Windows accent, a named color or your own. (#157, by @lukas0711)
- Search results are grouped into sections with headers. Apps show where they live instead of "App", and files and folders get their own icons. (#157, by @lukas0711)
- Now has a brightness slider for laptop screens and DDC/CI monitors. The Wi-Fi and Bluetooth tiles show their versions, such as Wi-Fi 6E. (#157, by @lukas0711)
- Now cards sit on one grid as tall as a search result, and the panel is only as tall as its grid. The Wi-Fi list shows known networks at once while it scans. (#157, by @lukas0711)
- The calculator follows the number format in Windows' region settings: where a comma is the decimal mark, `2,5 * 2` gives 5, and where it groups digits, `2,200 + 2` gives 2202. (#169, by @lukas0711)

### Changes

- With many windows of one app, window previews wrap into more rows and the title list into more columns, instead of hiding the rest behind "+N more". (#177, by @RayTrunk, fixes #146)
- **Transparency** starts at 70, so more of the backdrop shows through. Configs still on the old default of 60 move to 70 once.

### Fixes

- The dock comes back at its normal width after closing the launcher over a fullscreen app.
- Now's volume slider moves more smoothly, and its laptop brightness slider follows changes made in Windows.
- Clicking a focused app in the dock minimizes only its active window, not all of them, and clicking it again brings back the window you used last. (#162, by @waylaidwanderer, fixes #160)
- Moving the pointer diagonally toward a window preview keeps the previews open. (#163, by @waylaidwanderer, fixes #161)
- Power saver stays on after you turn it on. Windows checked its battery threshold again a second later and turned it off. Your threshold comes back when Power saver stops, also after a restart. (#158, by @lukas0711)
- **Open file location** opens the folder in the file manager you chose, instead of always in Explorer. (#159, by @lukas0711)
- Long titles in the dock's window list end in an ellipsis instead of wrapping onto a hidden second line. (#157, by @lukas0711)
- On Windows 10, the dock and launcher keep their Acrylic blur instead of switching to a solid color. (fixes #166)

## 0.9.1 - 2026-11-30

### New

- Hovering an app in the dock shows a live preview of each of its windows, with its title and a close button. Previews are the new default **Window list**, also for configs still on the old default. To go back, choose **Titles, for multiple windows** in Settings. (#143, #150)

### Fixes

- Turning off **Launcher at the bottom** or **Show the dock** no longer leaves a still picture of the old dock at the bottom of the screen, which stayed there even while autohide hid the new dock. (#141)

### Thanks

@JulienMaille built the base for window previews in #136.

## 0.9.0 - 2026-11-25

### New

- `dock_margin` in the config, or **Gap below the dock** under Appearance › Advanced in Settings, sets the gap below the dock, from 0 to 24 DIP. At 0 the dock sits on the screen edge, and with the dock kept visible, maximized windows get the space back. (#126, by @SorbetMango, fixes #125)
- With autohide on, the dock can stay up until a window covers it: turn on **Hide only when windows overlap**. (#128, fixes #110)
- Touching the bottom edge brings up the dock over fullscreen apps, also with **Keep the dock visible** on. (#129, fixes #114)
- Now opens the Sound controls in place, under its volume slider. (#130, fixes #100)
- Apps can be pinned to the dock from the launcher without opening them: select one and press Tab. (#127, part of #109)
- Right-click a result, or press Tab, for more actions such as Pin to dock. The selected result shows Tab when it has more. (#127)
- Now is laid out like quick settings: tiles for Wi-Fi, Bluetooth, Night light, Dark mode, Mute and Power saver, what's playing, and volume with its output. Power saver is greyed out while plugged in. Lock, Sleep, Restart and Shut down sit along the bottom. (#132, #134, fixes #109)

### Changes

- Settings is built into Wisp: it opens faster, uses less memory, and Wisp is now a single `wisp.exe` of about 2.5 MB instead of two files of 12 MB. Run `wisp.exe --settings` to open it from a script. (#135, fixes #59)
- Updates from 0.8 install as usual and remove the old `wisp-settings.exe`. (#135)

### Fixes

- With autohide on, the dock stays up while the pointer rests on the bottom edge beside it, instead of hiding and coming back in a loop. (#139, fixes #138)

### Thanks

@SorbetMango added the gap below the dock in #126.

## 0.8.2 - 2026-11-20

### Fixes

- The arrow in the dock lists only the notification icons missing from the dock, instead of all of them again. (#104, by @JulienMaille, fixes #40, #53)
- The arrow in the dock hides when no notification icons are behind it, instead of opening an empty popup. (#120, fixes #113)
- Right-clicking a hidden tray icon keeps the hidden icons open beside its menu, until the menu closes or you click elsewhere. Before, they closed as the menu opened. (#116, by @dogancemd)
- Tray icons of apps that started before Wisp, such as the Epic Games Launcher, answer clicks and right-clicks, and tray icons flicker less while Wisp starts. (#116, by @dogancemd)
- On a wired connection, including USB tethering, the dock shows Ethernet instead of Wi-Fi as disconnected. (#121, fixes #119)
- Windows Settings pages use your Windows language in launcher results and search. English names still work. (#118, fixes #117)

### Thanks

@JulienMaille and @dogancemd came back with #104 and #116.

## 0.8.1 - 2026-11-17

### Fixes

- Files and folders from search open on Windows in languages other than English, such as German or French. Before, they failed with a file-not-found error. (#103, fixes #101)

## 0.8.0 - 2026-11-16

### New

- Right-click an app in the dock for its Jump List: its recent files and its own tasks, as on the taskbar. (#90, fixes #74)
- Choose a color for the dock and the launcher in Settings, under Appearance > Advanced. Turn on Custom dock color, then pick a preset, set hue, saturation, lightness and alpha, or type a hex value or red, green and blue numbers. Text turns light or dark to stay readable, and with Acrylic the color's alpha sets how much of the theme's acrylic shows through. Turning the switch off returns to the theme's colors. (#72, by @Kendoismebutmaybenot, fixes #60)
- Open or close the launcher by tapping the Windows key alone. Turn on Use Win key in Settings, under Launcher; it replaces your shortcut, and Windows shortcuts such as Win+E still work. (#80)
- Turn Night Light on or off and switch Windows between dark and light mode from the launcher: type `night light`, or `theme`, `dark` or `light` for one toggle. Minimize, maximize, restore, close or keep on top the window you opened the launcher over. (#76, #78, fixes #62)
- File search also finds words inside file names, such as `report` in `bug-reporting.txt`. When [Everything](https://www.voidtools.com/) is running, Wisp asks it instead of the Windows index, so it also finds files on other drives and in folders the index skips; turn this off in Settings, under Files. (#57, by @RayTrunk, fixes #56)
- Wisp checks daily for stable updates and shows a notification once per version, with an update row in the launcher. Turn checks off in Settings. Metered connections and Nightly builds skip checks. (#77, fixes #43)
- When an update is available, the launcher shows a What's new row under it, opening the release notes, and the update notification opens Settings, where What's new sits beside Update. (#97, fixes #94)
- A dock app's right-click menu shows an arrow beside its name, opening New window, Run as administrator, Open file location and Properties. Pin to dock or Unpin from dock stays in the main menu. Close window or Close all windows shows when the app has windows, and End task shows when it is turned on for the taskbar in Windows Settings (System > For developers). Items that don't apply are hidden. (#73, by @Kendoismebutmaybenot)
- Hide the search button in the dock: turn off Search button in Settings, under Dock, or set `dock_search_button = false`. Your shortcut still opens the launcher. (#81, #82, by @SorbetMango, fixes #79)
- Find Windows tools by their program name, such as `cmd`, `taskmgr` or `regedit`, whatever the language of Windows. (#89, fixes #84)
- Type `wisp` or `settings` in the launcher to open Wisp's Settings, also while the taskbar and its tray icon are hidden. (#86)
- Hibernate from the launcher when the PC supports hibernation and has a hibernation file. (#87, fixes #83)
- Choose which screen the dock shows on, under Dock > Screen in Settings: the screen the pointer touches, the main screen, or a named one. The launcher opens there too. (#99, fixes #63)

### Fixes

- Wisp no longer quits, and the dock no longer gets stuck, when the dock changes while one of its menus is open. The dock keeps updating while a menu or a "Run as administrator" prompt is open. A crash now leaves a note in `wisp.log`. (#93, fixes #91)
- Windows Terminal and other Microsoft Store apps whose windows don't name their app now group with their pinned icon, and start from the dock. Before, a pinned Terminal did nothing when clicked. Pins made from such an app move to it on their own. (#73, by @Kendoismebutmaybenot)
- The dock shows when the pointer reaches the bottom of a screen with another screen below it. (#88, fixes #70)
- A fullscreen app on another screen no longer hides the dock. (#93)
- Switching to an app that has stopped responding no longer freezes the dock. (#93)
- Quitting no longer stalls for seconds with Keep the dock visible on.
- The dock stays while one of its menus is open, instead of sliding away under it.
- The dock no longer gets stuck when the display scale changes while the launcher opens or closes.
- Typing after closing a Wisp menu, such as opening Settings from the tray icon, no longer leaves the launcher half drawn and the dock gone. (fixes #58)
- The dock redraws at once after changing its icon size or turning autohide off, instead of showing a cut-off or empty dock for a second or two. (#93)
- The dock uses less CPU: it no longer wakes ten times a second to read the clock, volume and battery, no longer works while you drag other windows, and hides and restores the taskbar without holding up its own drawing. (#93)
- The volume sliders in the launcher follow the mouse while you hold the button, even past their ends, instead of jumping only when you let go. Clicking the speaker beside the main volume mutes or unmutes. (#98, by @dogancemd)
- Setting the volume to 0% mutes, as the Windows volume slider does. Before, some devices still played quietly at the lowest level. (#98, by @dogancemd)
- Pressing a toggle in the launcher many times in a row, such as Bluetooth, Wi-Fi, dark mode or play/pause, no longer keeps Windows switching for seconds afterwards: only the last press is applied. (#78)
- The launcher's backdrop and border look the same at the bottom and center of the screen, in both light and dark themes. (#75, fixes #45)

### Thanks

@Kendoismebutmaybenot and @dogancemd contributed their first pull requests to Wisp in this release: #72 and #73, and #98. @RayTrunk and @SorbetMango came back with #57, #81 and #82.

## 0.7.0 - 2026-11-12

### New

- **Arrange the dock your way.** Drag the launcher, apps, notification icons, status and clock to any place in the dock. The order is saved. (#65)

  <img src="https://github.com/SumirSeth/wisp/raw/v0.7.0/assets/0.7.0/dock-rearranged.png" width="513" alt="The same dock in three orders, with pinned File Explorer and Helium before running Paint and Notepad">

- **Choose your status icons.** Sound, battery, Wi-Fi and Bluetooth sit together in one 2x2 group. Hover for details, scroll over sound to change the volume, click to open Now. Each can stay in the group, get its own icon, or be hidden: in Settings, under Status. Own sound and battery icons show their percentage, and Wi-Fi shows its signal. (#64, #66, #67)

  <img src="https://github.com/SumirSeth/wisp/raw/v0.7.0/assets/0.7.0/status-options.png" width="317" alt="The status group as a 2x2, as 2x1 with sound and battery on their own, as four own icons, and with battery hidden">

  <img src="https://github.com/SumirSeth/wisp/raw/v0.7.0/assets/0.7.0/settings-status.png" width="588" alt="The Status settings: a switch to group status icons and a choice for each icon">

- **Pin apps to the dock.** Right-click an app and choose Pin to dock. Pinned apps stay in the dock, before running apps, and start with a click. (#54, by @SorbetMango, fixes #31)
- **Rearrange apps by dragging.** Drop an app among the pinned apps to pin it there, or among the running apps to unpin it. (#65, by @SorbetMango, fixes #32)
- **Wi-Fi and Bluetooth in Now.** Pick a network to connect, entering its password right there, or a Bluetooth audio device to connect or disconnect it. Turn Wi-Fi and Bluetooth on or off. Type "wifi" or "bluetooth" in the launcher to go straight there. (#68)
- Apps with more than one window open show a second dot under their dock icon. (#55)
- The autohide dock starts to slide in sooner when you move the pointer to the bottom edge. (#25, by @RayTrunk, fixes #20)
- Dock icons grow in as an app appears and shrink away as it closes, while the apps beside them slide over to make room. The dock and its notification flyout settle in with a small bounce, unless Windows animations are turned off.

### Thanks

@SorbetMango contributed their first pull request to Wisp in this release, and the dragging in #65 started from their fork.

## 0.6.1 - 2026-11-09

### Fixes

- The release zip has Wisp's files at its top level, so the install path stays the same across updates. (#50)
- Wisp installed with winget updates through `winget upgrade` instead of the Update button in Settings. (#50)

## 0.6.0 - 2026-11-09

### New

- **See an app's windows.** Hover an app with several windows to list them. Click one to switch to it, or middle-click to close it. (#21, by @JulienMaille)
- **Choose the dock's size.** Set the app icon size in Settings, from 24 to 40. The dock's height, spacing and status area scale with it. (#39, by @JulienMaille)

### Fixes

- Wisp hides the taskbar reliably when it starts. Before, the taskbar sometimes stayed visible for several seconds, especially with a second screen. (#30, by @RayTrunk, fixes #28)
- The Windows taskbar no longer flashes when you switch the dock between autohide and Keep the dock visible. (#24, by @RayTrunk, fixes #18)
- Notification icons keep reaching Wisp when Explorer shows its taskbar. (#38, fixes #19)
- Right-clicking the dock no longer shows a "Wisp" title strip across its top. (#34, by @RayTrunk, fixes #33)
- The best match stays selected while typing in the launcher when the mouse rests over the results. Move the mouse to highlight another result. (#36, fixes #35)
- Time searches now find English city names on non-English Windows, while still finding names in the Windows display language. (#37, fixes #26)
- The settings app is a third smaller to download (15.2 MB → 10.0 MB). (#46)
- Updates download the release zip, and Wisp tells you where to get Settings if it is missing. (#47)

## 0.5.0 - 2026-11-07

### New

- **Keep the dock visible.** A new option in Settings keeps the dock on screen and reserves its space, so maximized windows stop above it instead of going behind it. Full-screen apps still hide it, including apps that go full screen from a maximized window. (#9)
- **Click the app in front to minimize it**, like a taskbar button. Click it again to bring it back. (#14, by @JulienMaille)

### Fixes

- Wisp now hides the taskbar when you start it from the Start menu. Before, it could fail with "Could not find primary taskbar". (#8)
- Clicking an app in the dock now switches to it while Action Center, Start or search is open. (#13, by @JulienMaille, fixes #11)
- Dock icons keep their place when clicked instead of moving to the front. (#5, by @JulienMaille)
- Tray icons are sharp instead of pixelated. (#3, by @JulienMaille, fixes #2)
- Windows 10: icons and text use the Windows 10 fonts instead of drawing as boxes. (#10, for #1)
- The tray no longer comes up empty after starting Wisp from the Start menu. (#9)
- Turning "Keep the dock visible" on or off no longer freezes the dock and launcher for up to two seconds. (#9)
- Taskbar hiding retries reliably after Explorer restarts and display changes. (#8)
- An icon no longer stays raised after hovering the hidden-icons arrow. (#16)
- The "Show hidden icons" tooltip no longer covers its own flyout. (#17)
- Configs from older versions pick up new settings from the defaults. Configs from Wisp 0.3 keep the taskbar as before. (#8)

### Thanks

@JulienMaille contributed their first pull requests to Wisp in this release: #3, #5, #13 and #14.

## Earlier releases

See the [releases page](https://github.com/SumirSeth/wisp/releases) for 0.4.2 and earlier.
