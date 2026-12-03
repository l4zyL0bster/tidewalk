# The launcher window

Double-click `Launcher.cmd` in the repository folder (or the unpacked release). A fixed-size window opens (no scrolling;
hover any control for its description and active notes): pick settings, press Play. It needs `tidewalk.exe` and your own
copy of the title (the folder that holds its `MicrosoftGame.config`).

The launcher never downloads or installs anything, never changes your game folder, and never writes into the
repository. It starts `tidewalk.exe run <the title's program> --execute --console <Series S or X>` with the settings
you picked as `TIDEWALK_*` environment variables, hidden. Nothing the game prints is saved unless you tick "Write a log".

## Where things are found

- **tidewalk.exe**: next to `Launcher.cmd`, else `target\release\`, `target-plain\diag\`, `target\diag\`. Not found: the
  window says so and Play stays grey. `-Exe <path>` names one.
- **Game folder**: asked for with a folder picker the first time, then remembered. `TIDEWALK_GAME_DIR` pre-fills it
  until one is saved. The title's program is the one `MicrosoftGame.config` names, else the only `.exe` in the folder.
- **Settings**: `launcher.json` in the program's home folder: `TIDEWALK_HOME` if set, else `%LOCALAPPDATA%\tidewalk`.
  "Save settings" writes it. Backups (`backups\`) and run folders (`launcher-runs\`) are there too.
- **Working directory**: the folder of `tidewalk.exe`. The program needs nothing there (`tidewalk.toml` is optional).

## The choices

- **Console**: Series S (lighter, faster) or Series X (sharper, heavier).
- **Settings set**: Default changes nothing; the program decides. Tuned adds the speed settings of the author's PC
  (a Ryzen 9 9950X3D and an RTX 4090); it may be slower on yours.
- **Picture size** (Series X): 3840x2160, 2560x1440, or 1080p scaled up to 1440p.
- **Upscaler**: Off, DLSS (DLAA, Quality, Balanced, Performance, Ultra Performance), the game's own FSR (Series S), or
  FSR 4 (experimental). DLSS needs NVIDIA's files, FSR needs AMD's: run `tidewalk.exe get-dlss` or `get-fsr` once. Until
  then those choices are grey.
- **Frame generation**: DLSS, FSR 3 or FSR 4 (experimental). **Frames / real** (frames per real one): more than 2x needs an RTX 50 card.
- **Ray tracing**: the game's own; much slower.
- **Frame rate limit**: none by default (the game runs as fast as your PC allows). Other choices: 30 (the game's own),
  60, or a number of milliseconds per frame.
- **Window**: window, borderless full screen, or stretched full screen.
- **CPU placement** (processor placement, Tuned only): Auto works out which processor cores the program's busiest threads use. The rule
  was measured on 32 logical processors; on a PC with fewer than 24, mixed fast and efficient cores, or more than 64,
  Auto pins nothing. Off lets Windows decide; Manual takes a hex mask and two processor numbers.
- **Save folder**: empty means the program's own (`<home>\data`). **Copy the save folder before starting** puts a copy
  into `<home>\backups\play-<date>-<time>` first; the original is not touched. Skipped, after a question, if the
  folder holds over 20 GB or the disk is nearly full.
- **Record frame statistics**: off by default. Works only if Intel's PresentMon is already on your PATH; it writes `pm.csv` into the run
  folder. Otherwise the box is grey and says why.
- **Write a log (for bug reports)**: off by default. Off: the game's messages are thrown away and no run folder is
  made (one is still made if frame statistics are on). On: each start makes a run folder under `launcher-runs\` with
  `console.txt` in it. Tick it only when you want to report a problem, and attach that file.
- **Keyboard and mouse**: on by default, so you can play with keyboard and mouse. It turns on the native mouse path
  (1:1 mouse aiming and the keys described under "Keys and mouse" in the README). Untick it to play with a pad only.
- **Extra switches**: other settings as `NAME=value`, separated by spaces; `NAME=` alone removes one.

Play is refused, with the reason in red, when no valid game folder is chosen, a setting is impossible, or another
`tidewalk.exe` is already running.

**Compile shaders** runs `tidewalk.exe warm` with your current settings: it makes the host pipelines (the
shaders your graphics card needs) ahead of play, so the first minutes do not stutter. Your cache starts empty, so the
first compile after some play can take many minutes (the progress bar and an estimate show how far it is). Cancel stops it at any time;
the next compile goes on where this one stopped. The button is grey when Play is and while a compile runs; it refuses to start while the game runs. Its output is `warm.txt` in a `warm-<date>-<n>` folder under `launcher-runs\`. Closing the window cancels a compile.

**Compile shaders** can only build what the program already knows about: it makes the pipelines that earlier runs wrote down,
so on a fresh install play for a few minutes first, then use it.

## From the command line

```
Launcher.cmd -DryRun                       print the settings and command, start nothing
Launcher.cmd -Play                         start with the saved settings, no window
Launcher.cmd -Check                        build the window without showing it, run the self-check
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\launcher.ps1 -DryRun -Console series-x -Upscaler dlss-quality -FrameGen dlss
```

Options (all optional, they win over the saved ones): `-Exe`, `-GameDir` (your game folder), `-DataDir` (the save folder), `-Console series-s|series-x`,
`-Preset default|tuned`, `-Picture 4k|1440|1080to1440`, `-Upscaler off|dlss-dlaa|dlss-quality|dlss-balanced|dlss-performance|dlss-ultraperformance|fsr-title|fsr-pc`,
`-FrameGen off|dlss|fsr3|fsr4`, `-FrameGenX 2..6`, `-RayTracing off|on`, `-FrameCap title|60|none|custom` with `-CapMs`,
`-Window window|fullscreen|stretch`, `-Extra "NAME=value ..."`, `-Backup on|off`, `-FrameStats on|off`, `-Log on|off`, `-Mnk on|off`,
`-Cpu auto|off|manual` with `-CpuOwn`, `-CpuSubmit`, `-CpuSend`.

Run from a normal window, not as administrator.
