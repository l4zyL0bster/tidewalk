# Tidewalk

Tidewalk is an Xbox emulator for Windows that runs your own dump of one Xbox Series title natively on a PC, tuned for NVIDIA RTX cards. This repository and its releases contain no game files: you need your own legally obtained copy of the title.

## Start here

- **New to this?** Read the step-by-step guide: [docs/quick-start.md](docs/quick-start.md).
- **Download:** [`tidewalk.exe`](https://github.com/l4zyL0bster/tidewalk/raw/main/tidewalk.exe), in the root of this repository.
- `Launcher.cmd`: a window to pick settings and press Play.

## Our results

Measured by us on one PC: Ryzen 9 9950X3D, GeForce RTX 4090, Windows 11, 2560x1440.

Series X profile at 1440p, no ray tracing, no frame generation, no DLSS, frame rate uncapped:

| Scene | Frames a second |
|---|---|
| Heavy static scene (runs of 90 seconds, 2026-12-03) | 37 to 40 |
| Driving or turning the camera fast | 30 to 33 |

One more comparison, 2026-12-03, on the same PC, in the same view (Series X profile, 2560x1440, no frame limit, no ray tracing, no upscaler, no frame generation; a cinematic camera view of about 6,200 draws per frame; two 90-second runs each, interleaved): Tidewalk made 44.4 and 45.0 frames a second, with no frame over 100 ms. The Darner project (commit d8a3dec, its own default settings) made 38.7 and 38.6, with about 2.5 s of the 90 s spent in frames over 100 ms. This is one PC, one view and two runs each: it shows what we saw there, not a general result.

The aim is a steady 40 in heavy scenes. Work continues.

## Reporting a problem

**Reporting a problem?** Please attach **both** logs from the run that went
wrong. Without them we can only guess. Paste `%LOCALAPPDATA%` into the address
bar of File Explorer for the default paths below. With `TIDEWALK_HOME` set,
look for `logs` there. `tidewalk.exe config` shows the active `data_dir` for crash logs.

1. **The play log**, in `%LOCALAPPDATA%\tidewalk\logs\`: the newest
   `tidewalk-nvidia-play-<date>-<time>-<number>.log` (from `tidewalk.exe`) or
   `tidewalk-nvidia-<date>-<time>.log` (from the script launcher). The window
   shows its path at the start, on the line `Log: ...`.
2. **The crash log**: `%LOCALAPPDATA%\Tidewalk\data\<title id>\crashes.log`, and,
   if there is one from that run, the newest `tidewalk-<date>-<time>-<number>.crash.log`
   in `%LOCALAPPDATA%\Tidewalk\data\<title id>\temp\` (`<title id>` is the
   folder in `data` named by the title's id, eight hex digits).

Also say which GPU, Windows version (10 or 11) and release you used.

Many errors already have an answer in
[docs/troubleshooting.md](docs/troubleshooting.md): look there first.

## Advanced: settings and details

### Frame generation: what your card supports

| Your card | Frame generation | Limits |
| --- | --- | --- |
| GeForce RTX 40 and RTX 50 | **DLSS frame generation** | 2x on RTX 40; more than 2x (up to 6x) needs an RTX 50 |
| GeForce RTX 20 and RTX 30 | **AMD FSR 3 frame generation** | **2x at most**. DLSS upscaling works on these cards, so the Series X profile is fine |
| Other cards (no DLSS) | **None** | FSR 3 frame generation needs DLSS upscaling on, on both consoles |

- **At every start the game tells you** which one your card runs, and why
  not if it can't, at the top of the picture for the first 30 seconds (and
  in the console window).
- **F1 menu, FRAME GEN TYPE**: AUTO (DLSS where the card has it, else FSR 3),
  DLSS, or FSR 3 (also on an RTX 40/50, if you prefer it). FRAME GENERATION
  switches it off or on.
- FSR 3 needs DLSS upscaling on, on both consoles (so does a Series S picture
  other than 1280x720; with DLSS off the start says what was turned off).
- FSR 3 needs AMD's FidelityFX DLLs (`amd_fidelityfx_loader_dx12.dll` and
  `amd_fidelityfx_framegeneration_dx12.dll`, about 30 MB). They are AMD's and
  not part of this program. On a card without DLSS frame generation (or with
  FSR 3 chosen in F1) the first start of `tidewalk.exe` asks once whether to
  download them from AMD's own GitHub (the FidelityFX SDK);
  `tidewalk.exe get-fsr` does it later, and `Get-AMD-FSR.cmd` does it for the
  script launcher. Each file is checked against the copy this fork was tested
  with, and only loaded with AMD's valid signature. A `fidelityfx` folder next
  to `tidewalk.exe`, or `TIDEWALK_FIDELITYFX_DIR`, works too.


### Quick start: how to run it

**The easy way: one file, nothing to build**

1. Download [`tidewalk.exe`](https://github.com/l4zyL0bster/tidewalk/raw/main/tidewalk.exe) from the root of
   this repository.
2. Put it into the folder of **your own dump** of the title's Xbox Series
   build, next to the title's executable.
3. Double-click it. Windows may say the publisher is unknown (the file is not
   signed): "More info", then "Run anyway".

Prompts follow the F1 settings only, nothing is detected: Xbox button prompts
by default, keyboard keys when CONTROLS is KEYBOARD or MOUSE AND KEYBOARD is on.
Animated hold prompts keep their original icons. A custom mouse-and-keyboard
bindings file keeps the gamepad pictures.

- The first start asks once whether to download NVIDIA's DLSS and frame
  generation files (about 70 MB) from NVIDIA's own GitHub. They are NVIDIA's
  and are not part of this program; say no and the game still runs, with its
  own upscaling and no frame generation.
- Settings, saves, caches, logs and NVIDIA's and AMD's files are kept under
  `%LOCALAPPDATA%\tidewalk`. The one exception is on Windows 10. Its own Direct3D 12
  stops at shader model 6.5, and the game's translated shaders need 6.6. Without
  6.6 the game shows a black screen and closes within seconds. So the first start
  there offers to fetch Microsoft's newer Direct3D 12 runtime (the D3D12 Agility
  SDK, `D3D12Core.dll`, about 22 MB from nuget.org). It goes into a `D3D12`
  folder beside `tidewalk.exe`. `tidewalk.exe get-d3d12` does the same by hand,
  `Get-D3D12.cmd` does it for a build of your own (into `target\release\D3D12`),
  and `scripts\play-nvidia.ps1` (and `PLAY_FRAMEGEN.cmd`)
  runs it when that folder is missing and no device runs shader model 6.6.
  The file is checked against Microsoft's signature and the tested SHA-256.
  Windows 11 keeps using its own runtime. A `D3D12` folder that is already
  there (1.618, 1.620) is used at the version of its `D3D12Core.dll`. Before v2026.11.27.6 that version
  had to be 1.614, or Windows refused Direct3D 12 with `0x887E0003` (the
  fix in .4 and .5 did not take effect).
- To use another drive, set `$env:TIDEWALK_HOME = 'E:\Tidewalk Data'` in
  PowerShell, then run `.\tidewalk.exe config` in that window to check the cache
  and save directories. For future launches, run `setx TIDEWALK_HOME "E:\Tidewalk Data"`
  and open a fresh terminal from Start. Use an absolute path outside the repository.
  Tidewalk creates missing directories. Existing files stay in their original location.
  To keep using existing saves, copy the `data` folder with the game closed or
  point `TIDEWALK_DATA_DIR` at the existing folder.
- `TIDEWALK_CACHE_DIR` and `TIDEWALK_DATA_DIR` each override the corresponding
  `[paths]` entry in `tidewalk.toml`. Those entries take precedence over the
  `cache` and `data` defaults under `TIDEWALK_HOME`. `Play-Tidewalk.cmd` uses the same
  default cache, unless `TIDEWALK_CACHE_DIR` is set. GPU drivers and third-party
  SDKs manage their own internal caches separately.
- You need Windows 10 or 11, 32 GB of RAM or more, an SSD and an NVIDIA
  GeForce RTX card with a recent driver. This repository and its releases
  contain no game files.
- **The first start of each new version makes every shader first.** A new
  `tidewalk.exe`, with DLSS frame generation on, plays badly on its first
  start and normally from then on. So the first start translates and builds
  every shader before the game's first frame, says so on the console, and then
  plays normally. It takes a while, and it doesn't happen again
  for that version (a mark is kept in `%LOCALAPPDATA%\tidewalk\warmed`). The
  older behaviour, play ten seconds and start the game again, is still there:
  `--set TIDEWALK_WARMUP_RESTART=10`.

**Choosing a GPU on a PC with more than one**

If Tidewalk picks a different GPU than you intended, open PowerShell in the
folder containing `tidewalk.exe`. Set `TIDEWALK_ADAPTER` and launch from the same
window.

```powershell
$env:TIDEWALK_ADAPTER = 'RTX 5070 Ti'
.\tidewalk.exe
```

Replace `RTX 5070 Ti` with a distinctive part of your GPU's name. Tidewalk
uses the first hardware adapter whose name contains that text, ignoring case.
If no name matches, it uses its default selection. Check the `adapter` field
on the `host device on the card` line in the play log to see which GPU it chose.

**In the game**

In F1, **CONTROLS** selects Auto, Keyboard, Gamepad, or DualSense (Native). Save and restart to apply it. Auto keeps the mixed input behavior. Keyboard uses keyboard gamepad emulation. Mouse capture remains a separate setting for Auto and Keyboard. Gamepad accepts XInput and uses native Sony HID when XInput is unavailable. DualSense (Native) reads the original DualSense and DualSense Edge over USB or Bluetooth, even if a virtual XInput pad is present.

- **F1** brings up the settings menu (arrow keys + Enter, or mouse hover,
  left-click `<`/`>`/actions, right-click back/close, and scroll wheel): DLSS,
  frame generation, frame rate cap, and more.
- For controller navigation in F1, set `TIDEWALK_MENU_PAD=menu` before
  launch. Open F1 with the keyboard or a spare controller button mapped
  to F1 in your input software. On the physical pad in slot 0, D-pad
  up/down picks a row, left/right changes its value, A (Cross) activates it
  and B (Circle) goes back. Select **STATS PANEL (F3)** to toggle F3.
- To also open or close F1 with L3+R3, use `TIDEWALK_MENU_PAD=1`. Press the
  two sticks within 250 ms of each other while they overlap. Release both
  to rearm. When the game uses that pad, both clicks reach it on their original samples,
  so this shortcut can also trigger a game binding. Use `menu` with a
  dedicated F1 binding if the game uses that combination.
- Controller navigation is off by default. It takes only fresh navigation
  presses while F1 is open, focused and has no controller toggle pending.
  A consumed press stays held back until release or focus loss. In the
  background the full pad passes through. Other controller slots, analog
  sticks and triggers pass through.
- In mouse and keyboard mode, the menu can still read the slot-zero XInput
  pad while the game keeps its keyboard and mouse input. In **Key Bindings**,
  select a row with A, then press the keyboard key or mouse button to assign.
  B cancels a pending assignment or returns to Settings.
- **F3** shows the stats panel (frame rate, frame generation, draws, GPU and
  memory numbers).
- **Pads**: Xbox (XInput) pads, PlayStation 4 and 5 pads, and generic HID
  pads (DirectInput pads), such as the no-name USB pads sold as "PC
  Controller" or "USB Gamepad" (tested with a DragonRise "PC Controller",
  0079:0126). An Xbox pad, while one is connected, is read instead of them.
  Generic pads do not rumble. Their buttons follow the PlayStation
  look-alike layout (Logitech and Nintendo pads get those makers' usual
  numbering, not tested here). A flight stick or a wheel is read as a pad
  too; if one moves the camera by itself, turn generic pads off (below). If
  yours comes out wrong, run `tidewalk.exe pads` in a command prompt and
  press each button: it shows the number each one sends. Then add a line
  `TIDEWALK_PAD_BUTTONS=` to `%LOCALAPPDATA%\tidewalk\tidewalk-settings.txt`,
  with the numbers for A,B,X,Y,LB,RB,LT,RT,View,Menu,LS,RS (A is the bottom
  button). The default is `TIDEWALK_PAD_BUTTONS=3,2,4,1,5,6,7,8,9,10,11,12`.
  `TIDEWALK_GENERIC_PADS=0` turns generic pads off (`TIDEWALK_DUALSENSE=0`
  turns off only the PlayStation pads).
- **F9** manually toggles mouse cursor capture.

**Keys and mouse (native mouse path)**

- **F8** toggles vehicle camera auto-center bypass live (bypassed by default;
  `TIDEWALK_VEHICLE_AUTO_CENTER=1` re-enables it).
- **`[`** / **`]`** step mouse sensitivity down/up by 15%.
- **Native 1:1 mouse aiming & keyboard controls** (`TIDEWALK_NATIVE_MOUSE=1` by
  default; `=0` falls back to `TIDEWALK_MOUSE_CAPTURE`):
  - **Camera & menus**: raw mouse deltas drive 1:1 camera radians with native
    ADS/zoom scaling, and automatically release/restore the cursor on the Pause
    menu, Map, Shop/Modal UI, and the **F1** overlay (click back in to re-lock
    without firing or aiming).
  - **World Map (`TIDEWALK_MENU_MOUSE=1` by default)**: drag with `LMB` (past
    4 px threshold) or `MMB` for 1:1 cursor-anchored panning, `LMB` click =
    `A` (select / waypoint), `MMB` click = `X`, `RMB` = `B` (back), wheel =
    native cursor-pivot zoom in/out, `Mouse4`/`Mouse5` = `LB`/`RB` tabs.
  - **In-game menus (`TIDEWALK_MENU_MOUSE=1` by default)**: hover mouse to
    select menu items, `LMB` = `A` (select), `RMB` = `B` (back), scroll wheel =
    fast D-pad `Up` / `Down`, `Mouse4`/`Mouse5` = `LB` / `RB` tabs.
  - **On foot / aircraft**: `WASD` move/pitch, `LMB` = RT (fire), `RMB` = LT
    (aim), `MMB` / `H` / `Ctrl` = R3, `Shift` / `F` = L3, `Space` / `Enter` = A,
    `R` / `Backspace` = B, `X` / `Y`, `Q` = LB, `E` = RB, `Esc` = Menu,
    `Tab` = View, Arrow keys = D-pad (when no controller is attached, `IJKL` and
    `Z`/`C` also drive the stand-in right stick and triggers).
  - **Radial wheel (`Q`)**: moving the mouse selects sectors; scrolling the
    mouse wheel cycles sub-slot items via `RT` / `LT` (`TIDEWALK_WHEEL_SCROLL_INVERT=1`
    inverts wheel direction).
  - **Driving (non-aircraft vehicles)**: `W` = RT (throttle), `S` = LT
    (brake/reverse), `A`/`D` steer, `LShift`/`LCtrl` pitch forward/back
    (bikes/boats), `Space` = A, `E` = RB (handbrake), `F` = L3 (horn), `MMB` = R3
    (look behind), and when the radial wheel is closed `RMB` = LB / `LMB` = RB.
  - **Tuning env vars**: `TIDEWALK_MOUSE_SENS` (default `0.0015`),
    `TIDEWALK_MOUSE_INVERT_Y=1`, `TIDEWALK_WHEEL_SENS` (default `0.008`),
    `TIDEWALK_WHEEL_SCROLL_INVERT=1`, `TIDEWALK_MAP_DRAG_SENS` (default `2.5`),
    `TIDEWALK_MAP_DRAG_INVERT=1`, `TIDEWALK_MENU_MOUSE=0`,
    `TIDEWALK_VEHICLE_AUTO_CENTER=1`, `TIDEWALK_NATIVE_MOUSE=0`. With native
    aiming disabled, the existing **F1 > MOUSE AND KEYBOARD** mode uses the
    custom keys and sensitivity in `bindings.ini`.

**Building it yourself instead**

Install [Rust](https://rustup.rs) and the
[Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/)
with "Desktop development with C++", then in PowerShell:

```powershell
git clone https://github.com/l4zyL0bster/tidewalk
cd tidewalk
.\Get-NVIDIA-DLSS.cmd
powershell -ExecutionPolicy Bypass -File scripts\play-nvidia.ps1 -Exe 'D:\Games\MyDump\<the title's executable>'
```

Put the path to the title's executable in **your** dump in the last line. The
first start builds the layer, which takes a few minutes.

**Starting it through Steam (controller support)**

A game started outside Steam gets neither Steam's overlay nor Steam Input,
which is what a Stadia controller needs (over Bluetooth it is a generic HID
pad, not XInput, and Steam Input is what turns it into the virtual Xbox pad the
title reads). Steam starts `tidewalk.exe` itself:

1. Steam, **Games → Add a Non-Steam Game → Browse** → your `tidewalk.exe`
   (`target\release\tidewalk.exe` after a build, or the release's), then
   **Add Selected Programs**. Rename it if you like (right-click, Properties).

2. Right-click it, **Properties → Launch Options**, and put `play` and the path
   of the title's executable in **your own** dump there:

   ```
   play "D:\Games\MyDump\<the title's executable>"
   ```

   Switches go after it as `--set NAME=VALUE`, e.g.
   `play "D:\Games\MyDump\<the title's executable>" --set TIDEWALK_AMBIENT=0.8`.
   A `tidewalk.exe` beside the title's executable needs no launch options.

3. Controllers: Steam, **Settings → Controller** — turn on **Steam Input for
   Xbox/PlayStation controllers** and **Generic Gamepad Configuration Support**
   (a Stadia controller is a generic pad, so that second one is what makes
   Steam Input answer for it). Start the game from Steam and, in its controller
   settings, pick a gamepad template.

   The game has to be started from Steam for this: Steam Input only reaches a
   game Steam itself started. Pair the controller first (Stadia: hold
   **Stadia** + **Y** until the light flashes; Windows, Settings, Bluetooth),
   and check under Settings → Controller that Steam lists it.

   If nothing answers in the game, start it once with
   `... --set TIDEWALK_GAMEPAD_LOG=1`: the log
   (`%LOCALAPPDATA%\tidewalk\logs`, the file the console names on its `Log:`
   line) then says, per pad slot, which XInput path answered and what the pad
   sent, or that no pad answered it at all.

   **F1's MOUSE AND KEYBOARD (`TIDEWALK_MNK=1`) turns the pad reader off
   altogether** — the mouse and the keyboard stand in for the pad instead, and
   then neither the Stadia controller nor Steam Input's virtual pad is read.
   For a controller, switch MOUSE AND KEYBOARD off in F1 (the console line
   `mouse/keyboard on: ...` at the start says when it is on).

- The whole chain is what Steam started (its PowerShell, the script,
  `tidewalk.exe`, the title), so Steam counts the game as running and keeps its
  overlay and Steam Input on it until the game window closes.
- The F1 menu's saved settings stay where the script keeps them
  (`tidewalk-settings.txt` in this folder), because this runs the same script.
- **Release download instead:** if `tidewalk.exe` sits in your dump's folder, add
  *that* to Steam with no launch options — started with no arguments it plays
  the title beside it. Its switches are the built-in launcher's own, though,
  and its F1 menu saves to `%LOCALAPPDATA%\tidewalk\tidewalk-settings.txt`.

Options, requirements in full and the details are under
[How to run it](#how-to-run-it).

## About this project

A fork of [VIctory](https://github.com/Marvisak/VIctory), a compatibility layer
that runs an Xbox Series title natively on Windows from files **you** supply,
tuned for **NVIDIA RTX** cards.

> **This repository contains no game files, code or assets.** You need your
> own legally obtained copy of the title. It is not affiliated with or endorsed
> by the title's developer or publisher, nor by NVIDIA. See
> [docs/asset-policy.md](docs/asset-policy.md).

## Built from many projects, and from running every one of them

This repository did not come from one place, and the base it stands on today
is the end of a long comparison, not the start of the work.
We built, ran and measured many projects on the same NVIDIA PC:
[Marvisak's VIctory](https://github.com/Marvisak/VIctory),
[fxceless's fork](https://github.com/fxceless/victory-fork),
[the 7900 XTX fork](https://github.com/avatarmanz/VIctory-7900XTX),
[Belobug's](https://github.com/Belobug/VIctory-Belobug-AMD),
[DexNom's](https://github.com/DexNom/VIctory),
[CGBJ's cool_fox](https://github.com/codec-d/cool_fox), Kelvaroq's, Neptune,
others [CREDITS.md](CREDITS.md) names, and then
[foxhound](https://github.com/readmet3xt-lab/foxhound). On each we found what
stopped it on an RTX card, fixed or worked around it, measured the result, and
carried what we learned to the next. Every pull request sent here was built
and run on the same card before it was merged. No single project got here
alone, and choosing the base that runs best was only one result of that work.

### What this fork brings

Not one fix but a long line of them: days of work, much of it around the clock,
across every one of those codebases, more than 300 measured runs on the same
RTX PC, and each fault chased towards its cause before the next build. In rendering, in
speed, in the picture and in simply being able to play it:

**Rendering fixes**

- **Draws no longer skipped on NVIDIA.** NVIDIA caps the view heap below what
  the title asks for; thousands of draws a frame were dropped, the screen
  rarely updated and the character jumped from place to place. The pool of
  descriptor slots was reworked until almost none were.
- **Menus, loading screens and subtitles on Series S**, black until then (the
  interface plane laid over the game), and **faces that move** (their network
  carried through as integers): ported from fxceless's pull requests 1189 and
  927 and made to work on this card.
- **The intro video without flicker**: its frames came out of order.
- **Black blobs gone**: a single bad number from a shader, spread by blur and
  the upscaler into patches on faces and in the air, is caught where it is
  written.
- **White, hazy rooms explained and tamed**: the title's ray tracing was
  running with its structure builder off, so every ray missed. Which passes
  can be left out without filling the picture with rainbow glitter was worked
  out pass by pass.
- **The ray-tracing structure builder running on NVIDIA**, on CGBJ's renderer:
  the draws dropped for it went from thousands a frame to one.
- **White-outs with black holes further into the game** followed up in frames
  captured in play: thousands of draws a frame were being dropped there for
  that same missing structure.

**Speed**

- **Memory compares moved to the card.**
- **Settings measured, not guessed**: one switch at a time, on the same scene,
  run after run.
- **The base itself chosen by measurement**, at a higher resolution.
- **The 30 frames a second were the title's own frame interval**, not the
  layer's limit: found, and lifted.

**Picture and frames**

- **DLSS in place of the title's upscaler**, with its model and mode to choose.
- **DLSS frame generation with up to six frames shown for each one rendered**,
  switched and changed while playing, without a restart, once it was on at the
  start or made ready with `-FrameGenReady` (foxhound's is 2x, set at the start). By Streamline's own count it shows exactly 2, 4 and 6.
- **Why frame generation showed nothing on a full 12 GB card**, found and
  fixed: the card's memory is now shared out so that it has room.
- **The frame rate at the top left of the picture**: frames rendered a second
  and, with frame generation, frames shown.

**Playing it**

- **The F1 settings menu**, in every build: DLSS, frame generation, frame rate
  cap, console profile, picture size, the light estimates and the main speed
  switches, saved to `tidewalk-settings.txt` and applied at the next start
  ("SAVE AND RESTART NOW" does that for you, "SAVE AND CLOSE GAME" saves and
  closes the game; lines marked LIVE change at once).
- **The F3 stats panel**, in every build: frame rate and frame time, frames
  shown with frame generation, draws, how busy the GPU and the submitting
  thread are, copies, RAM and VRAM. The menu switches it too.
- **Open water without dark blocks.** Two of the title's water light programs
  run on 32-lane cards only in a form that left whole tiles of the sea dark
  (around boats, along shores, under bridges) and were costly for the card.
  They are left out there: no blocks, with water that is darker and bluer.
  WATER LIGHT in the menu (`TIDEWALK_WATER_LIGHT=1`) runs them again.
  `--set TIDEWALK_WATER_VOLUME_PORTALS=1` separately enables an experimental
  lowering for the volume-portals compute shader on 32-lane hosts. An explicit
  `TIDEWALK_WAVE_WIDE` setting takes precedence.
- **The screen stays on with a pad in hand.** The title's pad input arrives
  through GameInput's synthetic pad, which the system's activity timer never
  counts, so Windows turned the picture off mid-session on its display
  timeout. A display and sleep request is now held for the whole run
  (`TIDEWALK_KEEP_AWAKE=0` leaves the power plan alone).
- **One command to play**: the launcher builds the layer the first time and
  applies what the menu saved.
- **`Get-NVIDIA-DLSS.cmd`**: the eight NVIDIA files that are loaded, about
  70 MB, taken out of NVIDIA's 263 MB release without downloading the rest.
  NVIDIA's licence does not let a repository carry them, so they come from
  NVIDIA.

**Tested, not assumed**

- Every pull request sent here was read line by line and, where it touched the
  game, built and run on this card before it was merged: ten so far.

Where each of these is today: this fork's own code in this tree is the F1
menu, the stats panel in every build, the water light switch, frame
generation from 2x to 6x with its live switching and memory handling, the
lifted frame rate cap, the frame rate line, the launcher and the NVIDIA file
fetcher. The foxhound line carries the descriptor slots, the
compares on the card, the interface plane and the face network in its own
form. The black-blob scrub, the graphics card picker and the ray-tracing
builder path are in this repository's history, and come over as this base
turns out to need them.

### The base since 2026-11-26: foxhound

On 2026-11-26 this fork moved onto
[readmet3xt-lab/foxhound](https://github.com/readmet3xt-lab/foxhound)
(`02fc18a`, GPL-3.0-or-later). Its
tree is now this one's, with its history kept, and this fork's own additions
are on top.

What foxhound brings:

- the Series X profile at a native 2560x1440;
- DLSS Super Resolution and DLSS Frame Generation through NVIDIA Streamline,
  loaded when the game runs (nothing of NVIDIA's is needed to build);
- an estimate of indirect light and of reflections in place of the title's ray
  tracing, and fewer stalls at scene cuts.

What this fork has on top of it is under
[What this fork brings](#what-this-fork-brings) above.

## Where it stands

What is known to be wrong:

- **No ray tracing.** The title's own is off (`TIDEWALK_BVH_BUILDER=1`, or the
  menu's RAY TRACING, turns it on: slow and with a broken picture on this
  base). An estimate stands in for indirect light and reflections.
- **Frame generation needs room in the card's memory.** The layer fills the
  card with textures up to its budget; with frame generation on from the start
  the launcher holds a fifth of the budget back (a little less while it is only
  ready), so a few more textures can come late. Switched on from the menu on a
  full 12 GB card it can still say that memory is past the budget; it then
  runs, perhaps unevenly.
- **Frames are only generated while the game's window has the focus**, and
  about a second passes after a change before they come.
- **The first run of every new build stutters** while the driver compiles
  pipelines (foxhound's README, *Warming up*, says how to make them ahead).
- "SAVE AND RESTART NOW" can leave the old game's process behind without a
  window; it goes when the PC restarts.
- What foxhound lists as wrong (the heat-haze pass left out, hitches in
  cutscenes) applies here too.

## How to run it

You need Windows 10 or 11 (x64), a CPU with AVX2, 32 GB of RAM or more, an
SSD, an NVIDIA GeForce RTX card with a recent driver (RTX 40 or later for frame
generation, with hardware-accelerated GPU scheduling on; more than 2x needs an
RTX 50), [Rust](https://rustup.rs) (the toolchain is pinned), the Visual Studio
Build Tools with "Desktop development with C++", and **your own dump** of the
title's Xbox Series build (the folder with the title's executable).

The translated shaders need a D3D12 runtime and GPU driver that support Shader
Model 6.6 with directly indexed descriptor heaps. Parts of the world drawn with
mesh shaders also require GPU support (`D3D12_OPTIONS7`). GeForce RTX 20 series
and later have this feature. GeForce GTX 10 series cards lack it even with the
Agility SDK installed.

```powershell
git clone https://github.com/l4zyL0bster/tidewalk
cd tidewalk
copy tidewalk.example.toml tidewalk.toml      # then set game_dir to your dump's folder, outside this one
.\Get-NVIDIA-DLSS.cmd                        # once: NVIDIA's DLSS and frame generation files, about 70 MB
.\Get-D3D12.cmd                              # once, Windows 10 only: Microsoft's newer Direct3D 12 runtime, about 22 MB
scripts\play-nvidia.ps1 -Exe 'D:\Games\MyDump\<the title's executable>'
```

The first start builds the layer (a few minutes). `Get-NVIDIA-DLSS.cmd` gets
NVIDIA's files from
[NVIDIA-RTX/Streamline](https://github.com/NVIDIA-RTX/Streamline) into
`nvidia-sdk\` (git-ignored). They are NVIDIA's, under NVIDIA's licences, which
are saved beside them; this repository does not carry them and may not. Nothing
is downloaded unless you run that file; `TIDEWALK_STREAMLINE_DIR` names another
folder if you have the Streamline SDK already.

`scripts\play-nvidia.ps1` is the launcher for a build of your own; its options:

| Option | What |
|---|---|
| *(none)* | Series X profile, 2560x1440, DLSS Quality, no frame rate cap, frame generation ready but off |
| `-FrameGen`, `-FrameGenX 4` | frame generation on from the start, 2 to 6 frames shown for each one rendered |
| `-Dlss off` / `dlaa` / `balanced` / `performance` | the title's own upscaling, or another DLSS mode |
| `-Fps 60` | a frame rate cap (30 is the title's own) |
| `-SeriesS` | the Series S profile: 1280x720 inside, faster, softer |
| `-Res 1080to1440` / `4k` | scene at 1080p upscaled by the title / the stock 3840x2160 output |
| `-FrameGenReady` | frame generation made ready but off, so the F1 menu can switch it while playing (costs frame rate: ready, frames go through Streamline's swap chain; without it, a change in F1 takes effect at the next start) |
| `-FgType auto` / `dlss` / `fsr` | which frame generation (see the top of this page); FSR 3's DLLs from `TIDEWALK_FIDELITYFX_DIR`, else `amd-sdk\FidelityFX\bin` here |
| `-Preload` | every shader and the pipelines of earlier runs made before the game starts (once per build or driver; what is done is kept), with a progress window over the title's own splash screen: the step, how far it is, about how long is left, and Skip (or Esc) to start the game at once |
| `-Splash <file or URL>` / `-NoPreloadWindow` | another picture behind the preload's window (a URL is fetched once into `%LOCALAPPDATA%\tidewalk\splash`) / the preload's progress in the console only |
| `-Build diag` | the diagnostics build (slower; captures, timelines, recording time in the F3 panel) |
| `-More @{TIDEWALK_X='1'}`, `-More TIDEWALK_X=1` | add or override any switch (the second form where a hashtable cannot be written: PLAY_FRAMEGEN.cmd) |

The script reads F1 settings from `tidewalk-settings.txt` in `TIDEWALK_HOME`
when set, or in the repository folder by default. Rename that file to restore
the script defaults. To switch to full screen, start the game and run
`.\scripts\fullscreen.ps1` in another window. Alt+Enter toggles borderless
full screen; exclusive full screen isn't used. The launcher prints its
log path at startup. Run `tidewalk.exe config` to see the active save directory.

`Play-MyRig.cmd` (`scripts\play-rig.ps1`) is a wrapper around `tidewalk.exe play`
that checks the PC first (commit room, a game process left behind, fast and slow
cores, the card's memory) and picks the settings for it. Its `-Summary` turns a
run's log into frame rate, stalls and memory numbers, so settings can be compared.
See [docs/rig-launcher.md](docs/rig-launcher.md).

If the menu works but loading a scene closes the game, see the
[Windows memory troubleshooting guide](docs/windows-memory.md). It shows how
to check memory on systems with 32 GB of RAM or GPUs with 8 GB of VRAM.

## How it works, and the findings

- [docs/troubleshooting.md](docs/troubleshooting.md): common errors and what
  to do about them.
- [docs/architecture.md](docs/architecture.md): the layer's parts.
- [docs/dlss.md](docs/dlss.md): DLSS and Frame Generation.
- [docs/unified-memory-classes.md](docs/unified-memory-classes.md): copy-back
  by memory class (opt-in switches that skip copying back what the title does
  not read).
- [docs/linux-proton.md](docs/linux-proton.md): building on Linux and first
  runs under Proton (experimental).
- [docs/asset-policy.md](docs/asset-policy.md): what may and may not be in this
  repository.

## Credits

A tree of other people's work with a little on top. [CREDITS.md](CREDITS.md)
names what it is based on and from which commits, everyone whose commits are
in its history, every port and idea taken from another project with its
source, and the third-party notices.

- **[foxhound](https://github.com/readmet3xt-lab/foxhound)** by
  readmet3xt-lab: the base of this fork since 2026-11-26, and through it:
- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and its
  contributors: the loader, the runtime services, the Direct3D 12 back end and
  the shader recompiler.
- **[fxceless/victory-fork](https://github.com/fxceless/victory-fork)**,
  **[avatarmanz/VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX)**,
  **[codec-d/cool_fox](https://github.com/codec-d/cool_fox)**,
  **[DexNom/VIctory](https://github.com/DexNom/VIctory)**,
  **[Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD)**
  and the others foxhound's README names.
- Everyone who sent pull requests to this fork before the move; they are
  named in [CREDITS.md](CREDITS.md).
- Testing save sharing (F1 > EXPORT SAVE / IMPORT SAVE) with their own saves, in
  [discussion #520](https://github.com/trustno1-coder/VIctory-NVIDIA/discussions/520):
  [DueTonight](https://github.com/DueTonight) and
  [mikan123pro](https://github.com/mikan123pro).
- NVIDIA Streamline, DLSS and Reflex are NVIDIA's; they are loaded at run time
  from a folder you supply.
- Much of this fork's code was written with
  [Claude Code](https://claude.com/claude-code).

## License

GPL-3.0-or-later, as VIctory and foxhound. See [LICENSE](LICENSE); the one file
that is not covered is named in [docs/asset-policy.md](docs/asset-policy.md).
