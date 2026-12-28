# Benchmark results

## Wisp 1.0.0 (whole-word queries, Wisp only)

2026-12-25 · same machine as below · feat/plugins at efb3a76, release profile with the Nightly channel's name and folders · 30 trials · queries: notepad, paint, terminal, settings, calculator.
Wisp ran with its own settings folder, only `hotkey = "Ctrl+Alt+F9"` set and no plugins added. PowerToys Run was not running; the README compares with its October numbers (0.94.1).

| wisp | first run, median / p90 | second run, median / p90 |
| --- | --- | --- |
| Shortcut → launcher drawn | 18 / 27 ms | 18 / 26 ms |
| Shortcut → launcher settled | 22 / 34 ms | 26 / 39 ms |
| Shortcut → keyboard focus | 22 / 30 ms | 24 / 30 ms |
| Typing → first results | 14 / 17 ms | 9 / 22 ms |
| Typing → results settled | 147 / 203 ms | 181 / 231 ms |
| Private memory | 25.4 MB | 26.2 MB |
| Working set | 80.9 MB | 81.3 MB |
| Threads | 33 | 32 |
| CPU time while idle (10 s) | 0 ms | 0 ms |

The README uses the first run. The release `wisp.exe` is 5,213,696 bytes; 0.11.3 was 3,745,792 bytes. Most of the difference is the plugin system. Plugins that run their own program add its memory on top.

## Wisp from main (whole-word queries, Wisp only)

2026-12-16 · same machine as below · main at 2b556dc, release build with the C runtime linked in · 30 trials · queries: notepad, paint, terminal, settings, calculator.
Wisp ran with its own settings folder and only `hotkey = "Ctrl+Alt+F9"` set. PowerToys Run was turned off, so it was not measured again; the README compares with its October numbers on the same version (0.94.1).
Two runs gave the same medians except for typing → results settled (171 and 146 ms). The table shows the first run.

| wisp | median / p90 |
| --- | --- |
| Shortcut → launcher drawn | 23 / 25 ms |
| Shortcut → launcher settled | 23 / 25 ms |
| Shortcut → keyboard focus | 12 / 24 ms |
| Typing → first results | 13 / 20 ms |
| Typing → results settled | 171 / 232 ms |
| Private memory | 23.9 MB |
| Working set | 74.6 MB |
| Threads | 23 |
| CPU time while idle (10 s) | 0 ms |

Since 0.2.0 the launcher grows out of the dock. "Launcher drawn" is the first change in the measured area, which starts 70 px below the launcher's top edge, so it now includes part of that growth.

## Wisp 0.2.0 and PowerToys Run (whole-word queries)

2026-10-28 · 12th Gen Intel(R) Core(TM) i5-12500H · 16 GB RAM · Microsoft Windows 11 Home Single Language (build 26300) · 144 Hz display
PowerToys 0.94.1.0 with default Run config (`search_input_delay` 150 ms, `search_input_delay_fast` 50 ms) · 30 trials each
Queries: notepad, paint, terminal, settings, calculator. Wisp's typing results include file search.

Times are **median / p90** in milliseconds. The bold value in each row is the better one.

| | Wisp | PowerToys Run |
| --- | --- | --- |
| Shortcut → launcher drawn | **15 / 18 ms** | 30 / 38 ms |
| Shortcut → launcher settled | 204 / 280 ms | **42 / 49 ms** |
| Shortcut → keyboard focus | **15 / 18 ms** | 30 / 38 ms |
| Typing → first results | **24 / 37 ms** | 200 / 232 ms |
| Typing → results settled | **188 / 265 ms** | 437 / 544 ms |
| Private memory | **20.2 MB** | 289.7 MB |
| Working set | **67.6 MB** | 426.7 MB |
| Threads | **18** | 49 |
| CPU time while idle (10 s) | 15.6 ms | 15.6 ms |
| On disk | **0.8 MB** | 794.2 MB |

"Launcher settled" includes Wisp's acrylic fade-in (about 0.25 s). PowerToys Run
also requires the PowerToys host process (11.7 MB of private memory), which the
table excludes. Windows reports CPU time in steps of 15.6 ms.

After PowerToys Run is turned on, it ignores its shortcut until it finishes
indexing programs. On this machine that took several minutes, so wait for it
before you run the benchmark.
## Wisp 0.2.0 (whole-word queries, Wisp only)

2026-10-28 · same machine as below · 30 trials · queries: notepad, paint, terminal, settings, calculator.
Typing results include file search, which 0.2.0 adds. PowerToys Run was turned off, so it was not measured.

| wisp | median / p90 |
| --- | --- |
| Shortcut → launcher drawn | 9 / 15 ms |
| Shortcut → keyboard focus | 12 / 20 ms |
| Typing → first results | 9 / 18 ms |
| Typing → results settled | 125 / 207 ms |
| Private memory | 19.4 MB |
| Working set | 71.8 MB |
| Threads | 17 |
| CPU time while idle (10 s) | 0 ms |

## Wisp 0.1.0 and PowerToys Run (one-letter queries)

A bug in bench.ps1 joined the query list into one string, so each typing
trial below typed a single letter instead of a word. Both launchers received
the same input. bench.ps1 now types whole words.

2026-10-27 · 12th Gen Intel(R) Core(TM) i5-12500H · 16 GB RAM · Microsoft Windows 11 Home Single Language (build 26300) · 144 Hz display
PowerToys 0.94.1.0 with default Run config (`search_input_delay` 150 ms, `search_input_delay_fast` 50 ms) · 30 trials each

Times are **median / p90** in milliseconds. The benchmark sends keystrokes and
polls the screen to measure both launchers from outside their processes.
Times include compositor latency (one frame at 144 Hz takes 6.9 ms).
"Settled" means the time of the last detected screen change, including backdrop
animation. A change must affect more than 0.1% of the measured pixels.
Each changed pixel must have a total difference of at least 24 across its red,
green and blue channels. Both launchers run over the same static backdrop window.

| | wisp | PowerToys Run |
| --- | --- | --- |
| Shortcut → launcher drawn | **11 / 23 ms** | 29 / 35 ms |
| Shortcut → launcher settled | **273 / 282 ms** | 42 / 58 ms |
| Shortcut → keyboard focus | **23 / 31 ms** | 16 / 23 ms |
| Typing → first results | **21 / 21 ms** | 209 / 355 ms |
| Typing → results settled | **21 / 21 ms** | 333 / 356 ms |
| Private memory | **18.1 MB** | 297.7 MB |
| Working set | **66.4 MB** | 219.1 MB |
| Threads | **14** | 47 |
| CPU time while idle (10 s) | **0 ms** | 62.5 ms |
| On disk | **0.8 MB** | 794.2 MB |

PowerToys Run also requires the PowerToys host process
(12.9 MB of private memory). The table excludes the host process's memory.
The disk size covers the required PowerToys install.

Run `bench/bench.ps1` to repeat the measurements.
