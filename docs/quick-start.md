# Quick start

This page is for people who have never used a command line. Follow the steps
in order. Nothing here needs PowerShell or building anything.

Tidewalk is an Xbox emulator for Windows that runs **your own dump** of one Xbox
Series title on a PC. This repository and its releases contain **no game
files**. Without your own dump there is nothing to run.

## What you need

- **Your own dump** of the title's Xbox Series build: a folder on your PC that
  holds the title's executable.
- **Windows 10 or Windows 11**, 64-bit.
- **A processor with AVX2.** The program stops with a message if the processor
  does not have it.
- **32 GB of RAM or more.**
- **An SSD** to keep the dump and the program's files on.
- **An NVIDIA GeForce RTX graphics card** (RTX 20 series or newer) with a
  recent NVIDIA driver. GTX 10 and GTX 16 cards cannot run the game. AMD and
  Intel cards are not tested and may crash.

## Steps

1. Download **[`tidewalk.exe`](https://github.com/l4zyL0bster/tidewalk/raw/main/tidewalk.exe)** from the
   root of this repository.
2. Open the folder of your dump, the one that holds the title's executable.
   Copy `tidewalk.exe` into that same folder, next to the title's executable.
3. Double-click `tidewalk.exe`.
4. Windows may show a warning saying the publisher is unknown. The file is
   not signed. If you got it from the release page above, click **More info**,
   then **Run anyway**. Some virus scanners also call it a trojan: see
   [the Defender entry](troubleshooting.md#microsoft-defender-reports-tidewalkexe-as-a-trojan).
5. A console window (black, with text) opens. It prints lines about what the
   program is doing, and the game starts from there. It may ask questions
   (next section).

### The questions at the first start

The console window may ask, one at a time:

- **"Download them now? [Y/n]" about NVIDIA's DLSS and frame generation
  files** (about 70 MB, from NVIDIA's own GitHub). They are NVIDIA's and are
  not part of this program.
- **The same question about AMD's FSR 3 files** (about 30 MB, from AMD's own
  GitHub). This is asked only on a card that has no DLSS frame generation
  (before RTX 40), or if you choose FSR 3 in the settings menu.
- **"Download it now? [Y/n]" about Microsoft's newer Direct3D 12 files**
  (about 22 MB, from nuget.org). This is offered on Windows 10 only. Windows 11
  needs nothing.

To answer, click the console window, type `y` or `n`, and press Enter. Pressing
Enter alone means yes. Each question is asked once, and the program remembers
your answer.

What **no** means:

- No to NVIDIA's files: the game still runs, with its own upscaling and no
  frame generation.
- No to AMD's files: frame generation stays off on that card.
- No to Microsoft's files on Windows 10: the game may close within seconds
  after it starts, or show a black screen.

You can still get the files later. See
[the "I pressed N" entry](troubleshooting.md#i-pressed-n-when-asked-to-download-nvidias-or-amds-files).

## What to expect

- **The first start of each new version of `tidewalk.exe` can take a long
  time.** The window may say "First start of this version of tidewalk.exe:
  preloading shaders before the game starts." It then builds every shader
  before the game's first picture. This is normal. Wait. It is not repeated
  for that version.
- The game window opens after that. The first minutes of play can be rough
  while the graphics driver finishes its own work.
- **Compile shaders** (a button in the launcher window, see
  [launcher.md](launcher.md)) can only build the shaders the program already
  knows about, which it learns while you play. On a fresh install, play for a
  few minutes first, then use it.

## In the game

- **F1** opens and closes the settings menu. Move with the arrow keys, change
  a value with Left and Right, run a line with Enter, close with Esc or F1.
  The mouse works too. Some lines are marked as applying at once; the others
  apply at the next start.
- Settings you can change there include: DLSS, FRAME GENERATION, FRAME GEN
  TYPE, FRAME RATE CAP, FPS AT THE TOP, STATS PANEL (F3), FULLSCREEN (NO
  BORDER), CONTROLS, MOUSE CAPTURE, MOUSE AND KEYBOARD, KEY BINDINGS, GPU,
  CONSOLE and the picture size for it.
- The lines at the end of the menu do things:
  - **SAVE FOR NEXT START** keeps your settings.
  - **SAVE AND RESTART NOW** keeps them and starts the game again.
  - **SAVE AND CLOSE GAME** keeps them and closes the game.
  - **PRELOAD SHADERS** and **CLEAR SHADER CACHE** restart the game; each
    asks for a second Enter first.
  - **RESET ALL TO PLAY DEFAULTS** puts the settings back.
  - **EXPORT SAVE** and **IMPORT SAVE** copy a save out to, or in from, a
    `Saves` folder next to the title's executable.
  - **CLOSE** closes the menu only.
- **F3** shows a panel with the frame rate and other numbers.
- If the game stops at a screen to pick an account, press **Enter** (or **A**
  on an Xbox controller). It picks the offline local user.
- If the mouse does nothing in the game, press **F1**, set **MOUSE CAPTURE**
  to **ON**, and save.
- The game reads Xbox-style controllers. Other controllers need Steam Input
  or DS4Windows to look like one.

### Where your files are

Settings, saves, caches, logs and the downloaded NVIDIA and AMD files are kept
in `%LOCALAPPDATA%\tidewalk`. To open it, press the Windows key and the R key,
type `%LOCALAPPDATA%\tidewalk`, and press Enter.

- Saves: the `data` folder there.
- Logs: the `logs` folder there.
- Settings from the F1 menu: `tidewalk-settings.txt` there.

### How to close

Open F1 and choose **SAVE AND CLOSE GAME**.

## If something goes wrong

Look here first. Each link goes to the answer in
[troubleshooting.md](troubleshooting.md).

- Windows or a virus scanner blocks or deletes `tidewalk.exe`:
  [Defender reports a trojan](troubleshooting.md#microsoft-defender-reports-tidewalkexe-as-a-trojan).
- The game closes right after the first picture on Windows 10:
  [crash on Windows 10](troubleshooting.md#crash-at-0xb5a5f8-on-windows-10).
- Windows says Direct3D 12 cannot start (`0x887E0003`):
  [the `0x887E0003` entry](troubleshooting.md#0x887e0003-the-d3d12-sdk-version-configuration-of-the-host-exe-is-invalid).
- You have a GTX 10 or GTX 16 card:
  [GTX 10 or GTX 16](troubleshooting.md#gtx-10-or-gtx-16-series-card).
- The game does not react to the mouse:
  [mouse](troubleshooting.md#the-game-doesnt-react-to-the-mouse).
- Frame generation will not turn on:
  [frame generation](troubleshooting.md#frame-generation-doesnt-turn-on).

More answers, and the rest of the problems, are in
[troubleshooting.md](troubleshooting.md).

### Reporting a problem

Attach **both** logs from the run that went wrong. Without them the problem
can only be guessed at. Attach the files themselves, not a screenshot.

1. **The play log:** in `%LOCALAPPDATA%\tidewalk\logs\`, the newest file named
   like `tidewalk-nvidia-play-<date>-<time>-<number>.log`. The console window
   shows its path at the start, on the line `Log: ...`.
2. **The crash log:** `%LOCALAPPDATA%\Tidewalk\data\<title id>\crashes.log`,
   and, if there is one from that run, the newest
   `tidewalk-<date>-<time>-<number>.crash.log` in
   `%LOCALAPPDATA%\Tidewalk\data\<title id>\temp\`. `<title id>` is the folder
   inside `data` named with eight letters and digits.

Also say which graphics card, which Windows (10 or 11) and which release you
used. Never attach anything from the game's own folder.

## Safety notes

- Use only a dump of a game **you own**. This project does not provide game
  files.
- The program keeps its settings, saves, caches, logs and downloads under
  `%LOCALAPPDATA%\tidewalk`, not in the dump folder. Two things do go into the
  folder where you put `tidewalk.exe`: a `D3D12` folder, on Windows 10, if you
  say yes to Microsoft's files, and a `Saves` folder, if you use EXPORT SAVE.
- It downloads third-party files (NVIDIA's, AMD's, Microsoft's) only after
  asking you. AMD's and Microsoft's files are checked against the tested
  checksum and the maker's signature before they are used.
- `tidewalk.exe` is not signed (see step 4). To check that your copy is the
  released one, compare its SHA-256 with the one on the release page.

## Advanced settings

Anything beyond this page, such as building from source, choosing another
drive or another graphics card, and starting through Steam, is in the
[README](../README.md#advanced-settings-and-details).
