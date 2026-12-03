# Tidewalk launcher: a window to pick settings and press Play. Windows PowerShell 5.1 (the one every Windows has).
#   Launcher.cmd (repository root)    opens the window
#   scripts\launcher.ps1 -DryRun      prints the settings and the command line, starts nothing
#   scripts\launcher.ps1 -Check       builds the window without showing it and runs a self-check
#   scripts\launcher.ps1 -Play        starts with the saved (or given) settings, no window; prints the run folder
# Options for all of them: -Exe <tidewalk.exe>  -GameDir <folder>  -Console series-s|series-x  -Preset default|tuned
#   -Picture  -Upscaler  -FrameGen  -FrameGenX  -RayTracing  -FrameCap  -CapMs  -Window  -DataDir  -Extra  -Backup on|off
#   -FrameStats on|off  -Log on|off  -Mnk on|off  -Cpu auto|off|manual  -CpuOwn  -CpuSubmit  -CpuSend      (values: docs\launcher.md)
# Never downloads anything. Writes only under the program's home folder (TIDEWALK_HOME, else %LOCALAPPDATA%\tidewalk),
# never into the repository and never into the game folder. Settings: launcher.json in the home folder.
param(
    [switch]$DryRun, [switch]$Check, [switch]$Play,
    [string]$Exe, [string]$GameDir,
    [string]$Console, [string]$Preset, [string]$Picture, [string]$Upscaler, [string]$FrameGen, [string]$FrameGenX,
    [string]$RayTracing, [string]$FrameCap, [string]$CapMs, [string]$Window, [string]$DataDir, [string]$Extra,
    [string]$Backup, [string]$FrameStats, [string]$Log, [string]$Mnk, [string]$Cpu, [string]$CpuOwn, [string]$CpuSubmit, [string]$CpuSend
)
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$repo = Split-Path -Parent $here
# The same rule as crates\tidewalk-core\src\config.rs (home_override, default_dir).
$twHome = $(if ($env:TIDEWALK_HOME) { $env:TIDEWALK_HOME } else { Join-Path $env:LOCALAPPDATA 'tidewalk' })
$jsonPath = Join-Path $twHome 'launcher.json'

# ---- choices (value, text). Values are the ones -Console, -Upscaler ... take.
$opts = [ordered]@{
    Console    = @(@('series-s', 'Series S'), @('series-x', 'Series X'))
    Preset     = @(@('default', 'Default (the program''s own settings)'),
                   @('tuned', 'Tuned on a Ryzen 9 9950X3D + RTX 4090; may be slower elsewhere'))
    Picture    = @(@('4k', '3840x2160 (the console''s own)'), @('1440', '2560x1440'), @('1080to1440', '1080p scaled up to 1440p'))
    Upscaler   = @(@('off', 'Off (the game''s own)'), @('dlss-dlaa', 'DLAA'), @('dlss-quality', 'DLSS Quality'),
                   @('dlss-balanced', 'DLSS Balanced'), @('dlss-performance', 'DLSS Performance'),
                   @('dlss-ultraperformance', 'DLSS Ultra Performance'),
                   @('fsr-title', 'FSR, the game''s own FidelityFX (Series S)'), @('fsr-pc', 'FSR 4 (experimental, AMD RDNA 4 card)'))
    FrameGen   = @(@('off', 'Off'), @('dlss', 'DLSS Frame Generation'), @('fsr3', 'FSR 3 Frame Generation'),
                   @('fsr4', 'FSR 4 Frame Generation (experimental)'))
    FrameGenX  = @(@('2', '2x'), @('3', '3x'), @('4', '4x'), @('5', '5x'), @('6', '6x'))
    RayTracing = @(@('off', 'Off (estimated light)'), @('on', 'On (the game''s ray tracing)'))
    FrameCap   = @(@('title', '30 (the game''s own)'), @('60', '60'), @('none', 'No limit'), @('custom', 'Other (milliseconds per frame)'))
    Window     = @(@('window', 'Window'), @('fullscreen', 'Full screen (borderless)'), @('stretch', 'Full screen, stretched'))
    Cpu        = @(@('auto', 'Auto (worked out for this PC)'), @('off', 'Off (Windows decides)'), @('manual', 'Manual'))
}
$labels = @{ Console = 'Console'; Preset = 'Settings set'; Picture = 'Picture size'; Upscaler = 'Upscaler'
    FrameGen = 'Frame generation'; FrameGenX = 'Frames per real one'; RayTracing = 'Ray tracing'; FrameCap = 'Frame rate limit'
    Window = 'Window'; Cpu = 'Processor placement' }
$help = @{
    Console    = 'Which console the game thinks it runs on. Series S is lighter and faster; Series X looks sharper but needs a stronger PC.'
    Preset     = 'Default changes nothing: the program decides. Tuned adds a long list of speed settings that were measured on one PC.'
    Picture    = 'Series X only: how big the picture is. 4K is the console''s own size; the smaller ones run faster.'
    Upscaler   = 'Draws a smaller picture and scales it up, for speed. DLSS needs an NVIDIA RTX card; FSR needs AMD''s files. Off keeps the game''s own.'
    FrameGen   = 'Adds extra frames between real ones for smoother motion, with a little more delay. DLSS needs an RTX 40 card or newer.'
    FrameGenX  = 'How many frames are shown for each real one. More than 2x needs a GeForce RTX 50 card; other cards make 2x.'
    RayTracing = 'The game''s own ray-traced light and shadows. Looks better, but is much slower.'
    FrameCap   = 'The most frames per second the game may draw. The game''s own limit is 30; the game''s speed follows this setting.'
    Window     = 'Window keeps a border. Full screen (borderless) fills the screen; Alt+Enter switches while playing.'
    Cpu        = 'Keeps the program''s busiest threads on their own processor cores. Needs the Tuned set. Auto does nothing on PCs with fewer than 24 logical processors.'
}

$def = [ordered]@{
    Console = 'series-s'; Preset = 'default'; Picture = '4k'; Upscaler = 'off'; FrameGen = 'off'; FrameGenX = '2'
    RayTracing = 'off'; FrameCap = 'none'; CapMs = '16.667'; Window = 'window'
    GameDir = ''; DataDir = ''; Extra = ''; Backup = 'on'; FrameStats = 'off'
    # Log: write the game's console output to a file (off: nothing is written). Mnk: keyboard and mouse (TIDEWALK_MNK=1).
    Log = 'off'; Mnk = 'on'
    # Manual's three boxes; empty: what Auto works out on this PC is shown.
    Cpu = 'auto'; CpuOwn = ''; CpuSubmit = ''; CpuSend = ''
}

# Switches that are on in both sets (apps\tidewalk\src\play.rs and the F1 menu use the same ones), then the tuned set.
$base = 'TIDEWALK_THIN=1 TIDEWALK_JOIN_PARTS=8 TIDEWALK_RELAY=2 TIDEWALK_RELAY_COPY=1 TIDEWALK_WIDE_BACK=1 TIDEWALK_CARD_REHASH_RUNS=1 TIDEWALK_JOIN_COPIES=1 TIDEWALK_CARD_STEPS=2 TIDEWALK_CARD_AWAKE=1 TIDEWALK_CARD_BUFFERS_MIN_KB=64 TIDEWALK_INDIRECT_WINDOW=1 TIDEWALK_INDIRECT_BATCH=2 TIDEWALK_UPLOAD_AHEAD=1 TIDEWALK_SHOW_AFTER=1 TIDEWALK_MAP_THREADS=1 TIDEWALK_WC_NO_BACK=1 TIDEWALK_WC_NO_BACK_MIN_KB=1024 TIDEWALK_SOFT_VIEWS=copies TIDEWALK_TEXTURE_POOL=1 TIDEWALK_RIPE_BLOCKS=0 TIDEWALK_TEXTURE_NO_WAIT=1 TIDEWALK_TEXTURE_CATCHUP=0 TIDEWALK_TEXTURE_STAGE_MS=16 TIDEWALK_LEVELS_ON_DEMAND=0 TIDEWALK_PRELUDE_UPLOADS=1 TIDEWALK_SHOW_NEW_LATER=1 TIDEWALK_POOL_SMALL=0 TIDEWALK_TABLED_REREAD=1 TIDEWALK_QUEUE_HOST_TEXTURES=0 TIDEWALK_HEAP_SYNC_FIRST=1 TIDEWALK_SYNC_IN_PLACE=1 TIDEWALK_SPANS_QUICK=1 TIDEWALK_SYNC_FINE=1 TIDEWALK_HEAP_SYNC_AT_SUBMIT=1 TIDEWALK_EARLY_DEPTH=1 TIDEWALK_PIPELINE_BOOK=1 TIDEWALK_AMBIENT=0.8 TIDEWALK_AMBIENT_AIR=1.5 TIDEWALK_AMBIENT_SPECULAR=1 TIDEWALK_LEAVE_OUT=02384a60fda6f2d0,731a39171b568298'
$tuned = 'TIDEWALK_SEND_THREAD=1 TIDEWALK_FAULT_UNLOCKED=1 TIDEWALK_SEND_GATE=narrow TIDEWALK_ARM_OUTSIDE=1 TIDEWALK_HEAP_WRITE_WATCH=1 TIDEWALK_ALLOC_WRITE_WATCH=1 TIDEWALK_WIDE_CHUNK=8 TIDEWALK_ASK_FIRST=1 TIDEWALK_SEND_WB=0 TIDEWALK_WAIT_SPIN=200 TIDEWALK_REFRESH_LOCKLESS=1 TIDEWALK_RETIRE_BATCH=1 TIDEWALK_SLOT_REFS=list TIDEWALK_TEXTURE_TURN_SPREAD=1 TIDEWALK_CARD_WINDOWS_MB=1024 TIDEWALK_FRONT_SIFT=1 TIDEWALK_SIFT_IN_PASS=1 TIDEWALK_SETTLE_UNLOCKED=1 TIDEWALK_CLOSE_LEAN=1 TIDEWALK_REFRESH_MERGE=1 TIDEWALK_GUARDS_LEAN=1 TIDEWALK_GUARDS_SPIN=100 TIDEWALK_COVER_LATER=1 TIDEWALK_HEAP_COLD=1 TIDEWALK_HOST_TEXTURE_SWEEP=0 TIDEWALK_SWEEP_UNMAPPED=0 TIDEWALK_PROCESS_MEMORY=0 TIDEWALK_OWN_CPUS=ffffc000 TIDEWALK_SUBMIT_CPU=14 TIDEWALK_SEND_CPU=15 TIDEWALK_LDS_SAME_WRITES=1 TIDEWALK_FLOAT_LOOSE=all TIDEWALK_FLOAT_LOOSE_STAGES=all TIDEWALK_SCRATCH_CARD=1 TIDEWALK_ALIAS_CAST=1 TIDEWALK_WINDOWS_BAR_MB=6144 TIDEWALK_SEND_BAR=1 TIDEWALK_RT_OFF_LEAN=1 TIDEWALK_CLAMP_HEAD=1 TIDEWALK_MOVREL_BOUND=1 TIDEWALK_READS_EARLY=1 TIDEWALK_THIN_LONG_FIRST=8 TIDEWALK_COARSE_STREAM=1 TIDEWALK_SHAPES_ONCE=1 TIDEWALK_RESIDENT_AHEAD=1'
$notOnX = 'TIDEWALK_RETIRE_BATCH', 'TIDEWALK_SLOT_REFS'   # they were measured to slow the Series X profile down
# Settings of the caller's own window that the program should still see (where its files are, which card).
$keepEnv = 'TIDEWALK_HOME', 'TIDEWALK_ADAPTER', 'TIDEWALK_CONFIG', 'TIDEWALK_CACHE_DIR', 'TIDEWALK_LOG', 'TIDEWALK_STREAMLINE_DIR', 'TIDEWALK_FIDELITYFX_DIR'

# ---- processor placement. The three tuned values above were measured on one PC (16 cores, 32 logical processors),
# so Auto works them out from this PC with the rule of crates\tidewalk-gpu\src\own_cpus.rs (auto_of; keep the two alike)
# and pins nothing where the rule does not apply.
$cpuVars = 'TIDEWALK_OWN_CPUS', 'TIDEWALK_SUBMIT_CPU', 'TIDEWALK_SEND_CPU'
# For the logical processors $numbers of efficiency classes $classes in $groups processor groups:
# @{ Own (hex mask); Submit; Send; Why }, with '' where nothing is pinned.
function Get-CpuLayout($groups, $numbers, $classes) {
    $none = @{ Own = ''; Submit = ''; Send = '' }; $count = @($numbers).Count
    if ($groups -gt 1) { $none.Why = 'more than 64 logical processors (processor groups) are not supported, so nothing is pinned'; return $none }
    if (@($classes | Sort-Object -Unique).Count -gt 1) { $none.Why = 'this PC mixes fast and efficient cores, which was not measured, so nothing is pinned'; return $none }
    $ours = @($numbers | Sort-Object | Select-Object -Skip 14)
    if ($ours.Count -lt 10) { $none.Why = "$count logical processors (under 24) was not measured, so nothing is pinned"; return $none }
    $mask = [uint64]0; foreach ($n in $ours) { $mask = $mask -bor ([uint64]1 -shl $n) }
    $hex = '{0:x}' -f $mask
    return @{ Own = $hex; Submit = "$($ours[0])"; Send = "$($ours[1])"
        Why = "$count logical processors: ours $hex, submit $($ours[0]), send $($ours[1])$(if ($count -ne 32) { '; measured with 32 only' })" }
}
$script:cpuRead = $false; $script:autoCpus = $null
# Get-CpuLayout for this PC, or $null if the processors cannot be read. Read once, on first use.
function Get-AutoCpus {
    if ($script:cpuRead) { return $script:autoCpus }
    $script:cpuRead = $true
    try {
        Add-Type -TypeDefinition @'
using System; using System.Collections.Generic; using System.Runtime.InteropServices;
public static class LauncherCpuSets {
    [DllImport("kernel32.dll")] static extern bool GetSystemCpuSetInformation(IntPtr info, int length, out int returned, IntPtr process, int flags);
    [DllImport("kernel32.dll")] static extern ushort GetActiveProcessorGroupCount();
    // Group 0's sets as pairs (logical processor, efficiency class), then the number of processor groups; null on failure.
    public static int[] Read() {
        int bytes; GetSystemCpuSetInformation(IntPtr.Zero, 0, out bytes, IntPtr.Zero, 0);
        if (bytes <= 0) return null;
        IntPtr buffer = Marshal.AllocHGlobal(bytes);
        try {
            if (!GetSystemCpuSetInformation(buffer, bytes, out bytes, IntPtr.Zero, 0)) return null;
            var rows = new List<int>();
            // SYSTEM_CPU_SET_INFORMATION: Size 0, Type 4, Id 8, Group 12, LogicalProcessorIndex 14, EfficiencyClass 18.
            for (int at = 0; at + 20 <= bytes; ) {
                int size = Marshal.ReadInt32(buffer, at); if (size <= 0) break;
                if (Marshal.ReadInt16(buffer, at + 12) == 0) { rows.Add(Marshal.ReadByte(buffer, at + 14)); rows.Add(Marshal.ReadByte(buffer, at + 18)); }
                at += size;
            }
            rows.Add(GetActiveProcessorGroupCount());
            return rows.ToArray();
        } finally { Marshal.FreeHGlobal(buffer); }
    }
}
'@
        $rows = [LauncherCpuSets]::Read(); if (-not $rows) { return $null }
        # The game inherits this process's affinity, so only those processors count.
        $allowed = [Diagnostics.Process]::GetCurrentProcess().ProcessorAffinity.ToInt64(); if ($allowed -eq 0) { $allowed = -1 }
        $numbers = @(); $classes = @()
        for ($i = 0; $i + 1 -lt $rows.Count - 1; $i += 2) {
            if ($rows[$i] -lt 64 -and (($allowed -shr $rows[$i]) -band 1)) { $numbers += $rows[$i]; $classes += $rows[$i + 1] }
        }
        $script:autoCpus = Get-CpuLayout $rows[-1] $numbers $classes
    } catch { $script:autoCpus = $null }
    return $script:autoCpus
}

# ---- settings: defaults, then launcher.json, then the command line
$cfg = [ordered]@{}; foreach ($k in $def.Keys) { $cfg[$k] = $def[$k] }
if (Test-Path -LiteralPath $jsonPath) {
    try {
        $saved = Get-Content -LiteralPath $jsonPath -Raw | ConvertFrom-Json
        foreach ($p in $saved.PSObject.Properties) { if ($def.Contains($p.Name) -and $null -ne $p.Value) { $cfg[$p.Name] = [string]$p.Value } }
    } catch { Write-Warning "launcher.json was not read ($($_.Exception.Message)); the standard settings are used" }
}
foreach ($k in $def.Keys) { if ($PSBoundParameters.ContainsKey($k)) { $cfg[$k] = [string]$PSBoundParameters[$k] } }
# TIDEWALK_GAME_DIR only fills the box while no folder was chosen or saved.
if (-not "$($cfg.GameDir)".Trim() -and $env:TIDEWALK_GAME_DIR) { $cfg.GameDir = $env:TIDEWALK_GAME_DIR }

# ---- where the program is: beside the launcher's repository folder, then the build folders, as the scripts do
function Find-Exe {
    if ($Exe) { return $Exe }
    foreach ($c in "$repo\tidewalk.exe", "$repo\target\release\tidewalk.exe", "$repo\target-plain\diag\tidewalk.exe", "$repo\target\diag\tidewalk.exe") {
        if (Test-Path -LiteralPath $c -PathType Leaf) { return $c }
    }
    return $null
}
$exePath = Find-Exe
$noExeText = "tidewalk.exe was not found. Download the release from https://github.com/l4zyL0bster/tidewalk/releases/latest and unpack it next to Launcher.cmd, or build it (README.md, 'How to run it'). The launcher does not download or build anything."

# The title's program in the game folder: the one MicrosoftGame.config names, else the only .exe there
# (the rule of find_title in apps\tidewalk\src\play.rs). $null if there is none.
function Find-GameExe($dir) {
    if (-not "$dir".Trim() -or -not (Test-Path -LiteralPath $dir -PathType Container)) { return $null }
    $manifest = Join-Path $dir 'MicrosoftGame.config'
    if (Test-Path -LiteralPath $manifest -PathType Leaf) {
        $text = Get-Content -LiteralPath $manifest -Raw
        if ($text -and $text -match '<Executable\s[^>]*?Name\s*=\s*["'']([^"'']+)["'']') {
            $p = Join-Path $dir $Matches[1]
            if (Test-Path -LiteralPath $p -PathType Leaf) { return $p }
        }
    }
    $exes = @(Get-ChildItem -LiteralPath $dir -File -Filter '*.exe' -ErrorAction SilentlyContinue)
    if ($exes.Count -eq 1) { return $exes[0].FullName }
    return $null
}

# ---- NVIDIA's and AMD's files: looked for where the program looks (play.rs: streamline_dir, fidelityfx_dir), never fetched
function Find-Dir($dirs, $files) {
    foreach ($d in $dirs) {
        if (-not $d) { continue }
        $missing = @($files | Where-Object { -not (Test-Path -LiteralPath (Join-Path $d $_)) })
        if ($missing.Count -eq 0) { return $d }
    }
    return $null
}
$exeDir = $(if ($exePath) { Split-Path -Parent $exePath } else { '' })
$slWhere = Join-Path $twHome 'nvidia-sdk\Streamline\bin\x64'   # where `tidewalk.exe get-dlss` puts them
$fxWhere = Join-Path $twHome 'amd-fidelityfx'                  # where `tidewalk.exe get-fsr` puts them
$slDirs = $env:TIDEWALK_STREAMLINE_DIR, $slWhere, "$exeDir\nvidia-sdk\Streamline\bin\x64", $exeDir, "$repo\nvidia-sdk\Streamline\bin\x64"
$fxDirs = $env:TIDEWALK_FIDELITYFX_DIR, $fxWhere, "$exeDir\fidelityfx", "$exeDir\amd-sdk\FidelityFX\bin", $exeDir, "$repo\amd-sdk\FidelityFX\bin"
$dlssFiles = 'sl.interposer.dll', 'sl.common.dll', 'sl.dlss.dll', 'nvngx_dlss.dll'
$fgFiles = $dlssFiles + 'sl.dlss_g.dll', 'sl.reflex.dll', 'sl.pcl.dll', 'nvngx_dlssg.dll'
$fsr3Files = 'amd_fidelityfx_loader_dx12.dll', 'amd_fidelityfx_framegeneration_dx12.dll'
$fsrPcFiles = 'amd_fidelityfx_loader_dx12.dll', 'amd_fidelityfx_upscaler_dx12.dll'
$slDir = Find-Dir $slDirs $dlssFiles
$slFgDir = Find-Dir $slDirs $fgFiles
$fx3Dir = Find-Dir $fxDirs $fsr3Files
$fxPcDir = Find-Dir $fxDirs $fsrPcFiles
$fx4Dir = Find-Dir $fxDirs ($fsrPcFiles + $fsr3Files)
$getDlss = "NVIDIA's files are missing. Run 'tidewalk.exe get-dlss' once (it asks before it downloads)."
$getFsr = "AMD's files are missing. Run 'tidewalk.exe get-fsr' once (it asks before it downloads)."

# Frame statistics: PresentMon, only if it is already on the PATH. Nothing is downloaded or installed.
$pmCmd = Get-Command 'presentmon*.exe' -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
$pmExe = $(if ($pmCmd) { $pmCmd.Source } else { $null })
$pmMissing = $(if (-not $pmExe) { 'PresentMon was not found on your PATH (it is a free tool from Intel; the launcher does not install it)' })
function Get-PmArgs($out, $gameName) { return '--process_name', $gameName, '--output_file', "`"$out\pm.csv`"", '--no_console_stats', '--stop_existing_session' }

# Starts PresentMon, and a hidden helper that stops it once process $gamePid exits, also after this window closed.
function Start-FrameStats($out, $gamePid, $gameName) {
    $pm = Start-Process -FilePath $pmExe -ArgumentList (Get-PmArgs $out $gameName) -WindowStyle Hidden -PassThru
    $id = $pm.Id
    # taskkill without /F closes its console, so PresentMon ends its CSV itself; /F only if it is still there after 10 s.
    $stop = "Wait-Process -Id $gamePid -ErrorAction SilentlyContinue; taskkill.exe /PID $id | Out-Null; Start-Sleep 10; if (Get-Process -Id $id -ErrorAction SilentlyContinue) { taskkill.exe /F /PID $id | Out-Null }"
    $h = Start-Process powershell.exe -ArgumentList '-NoProfile', '-WindowStyle', 'Hidden', '-Command', $stop -WindowStyle Hidden -PassThru
    return @{ Pm = $pm; Helper = $h }
}

# "<control>:<key>" -> why that choice cannot be used with the settings $s.
function Get-Blocked($s) {
    $b = @{}
    if (-not $slDir) { foreach ($o in $opts.Upscaler) { if ($o[0] -like 'dlss-*') { $b["Upscaler:$($o[0])"] = "DLSS: $getDlss" } } }
    if ($s.Console -eq 'series-x') { $b['Upscaler:fsr-title'] = 'The game''s own FSR is for Series S only' }
    if (-not $fxPcDir) { $b['Upscaler:fsr-pc'] = "FSR 4: $getFsr" }
    $dlss = $s.Upscaler -like 'dlss-*'
    if (-not $dlss) { $b['FrameGen:dlss'] = 'DLSS Frame Generation needs a DLSS upscaler above' }
    elseif (-not $slFgDir) { $b['FrameGen:dlss'] = "DLSS Frame Generation: $getDlss" }
    if (-not $dlss -or $s.Upscaler -eq 'dlss-dlaa') { $b['FrameGen:fsr3'] = 'FSR 3 Frame Generation needs a DLSS upscaler above (not DLAA)' }
    elseif (-not $fx3Dir) { $b['FrameGen:fsr3'] = "FSR 3 Frame Generation: $getFsr" }
    if ($s.Upscaler -ne 'fsr-pc') { $b['FrameGen:fsr4'] = 'FSR 4 Frame Generation needs the FSR 4 upscaler above' }
    elseif (-not $fx4Dir) { $b['FrameGen:fsr4'] = "FSR 4 Frame Generation: $getFsr" }
    if ($s.FrameGen -in 'fsr3', 'fsr4') { foreach ($x in '3', '4', '5', '6') { $b["FrameGenX:$x"] = 'FSR makes 2x only' } }
    return $b
}

# The save folder the program uses: the box, else TIDEWALK_DATA_DIR, else its default (config.rs: default_dir).
function Get-DataDir($s) {
    if ("$($s.DataDir)".Trim()) { return "$($s.DataDir)".Trim() }
    if ($env:TIDEWALK_DATA_DIR) { return $env:TIDEWALK_DATA_DIR }
    return Join-Path $twHome 'data'
}
# True if $inner is $outer or below it (paths need not exist).
function Test-Inside($inner, $outer) {
    try { $i = [IO.Path]::GetFullPath("$inner").TrimEnd('\') + '\'; $o = [IO.Path]::GetFullPath("$outer").TrimEnd('\') + '\' } catch { return $false }
    return $i.StartsWith($o, [StringComparison]::OrdinalIgnoreCase)
}

# The environment and command line for the settings $s; Notes by control, Problems stop a start.
function Resolve-Run($s) {
    $vars = [ordered]@{}; $notes = [ordered]@{}; $problems = @()
    function note($c, $t) { if (-not $notes.Contains($c)) { $notes[$c] = @() }; $notes[$c] += $t }
    foreach ($c in $opts.Keys) {
        if (@($opts[$c] | Where-Object { $_[0] -eq $s[$c] }).Count -eq 0) { $problems += "${c}: '$($s[$c])' is not one of: $(($opts[$c] | ForEach-Object { $_[0] }) -join ', ')" }
    }
    if ($s.Backup -notin 'on', 'off') { $problems += "Backup: '$($s.Backup)' is not on or off" }
    if ($s.FrameStats -notin 'on', 'off') { $problems += "FrameStats: '$($s.FrameStats)' is not on or off" }
    foreach ($c in 'Log', 'Mnk') { if ($s[$c] -notin 'on', 'off') { $problems += "${c}: '$($s[$c])' is not on or off" } }
    $blocked = Get-Blocked $s
    foreach ($c in 'Upscaler', 'FrameGen') { if ($blocked.ContainsKey("${c}:$($s[$c])")) { $problems += $blocked["${c}:$($s[$c])"] } }
    $x = $s.Console -eq 'series-x'
    $gameDir = "$($s.GameDir)".Trim(); $gameExe = $null
    $dataDir = Get-DataDir $s

    foreach ($k in $keepEnv) { $v = [Environment]::GetEnvironmentVariable($k); if ($v) { $vars[$k] = $v } }
    $vars['TIDEWALK_DATA_DIR'] = $dataDir
    if ($gameDir) { $vars['TIDEWALK_GAME_DIR'] = $gameDir }
    if ($s.Preset -eq 'tuned') {
        foreach ($p in ($base + ' ' + $tuned) -split ' ') { $k, $v = $p -split '=', 2; if (-not ($x -and $k -in $notOnX)) { $vars[$k] = $v } }
        if ($x) { note 'Preset' 'On Series X two of the tuned settings are left out (they slowed it down).' }
        $cpus = @{ Own = ''; Submit = ''; Send = '' }; $place = 'off'
        if ($s.Cpu -eq 'auto') {
            $a = Get-AutoCpus
            if ($a -and $a.Own) { $cpus = $a; $place = 'auto'; note 'Cpu' $a.Why }
            else { note 'Cpu' "Nothing is pinned: $(if ($a) { $a.Why } else { 'the processors could not be read' })" }
        } elseif ($s.Cpu -eq 'manual') {
            $cpus = @{ Own = "$($s.CpuOwn)".Trim(); Submit = "$($s.CpuSubmit)".Trim(); Send = "$($s.CpuSend)".Trim() }; $place = 'manual'
            if ($cpus.Own -notmatch '^(0[xX])?[0-9a-fA-F]{0,16}$') { $problems += "Processor placement: '$($cpus.Own)' is not a hexadecimal mask of logical processors (like ffffc000) or empty" }
            foreach ($f in 'Submit', 'Send') { if ($cpus[$f] -notmatch '^(|[0-9]|[1-5][0-9]|6[0-3])$') { $problems += "Processor placement: $($f.ToLower()) '$($cpus[$f])' is not a logical processor from 0 to 63 or empty" } }
            if ($cpus.Submit -ne '' -and $cpus.Submit -eq $cpus.Send) { $problems += "Processor placement: submit and send are both on processor $($cpus.Send); give each its own" }
            note 'Cpu' 'a hex mask, then one processor number each; empty means not pinned'
        } else { note 'Cpu' 'none of our threads is pinned' }
        $i = 0; foreach ($f in 'Own', 'Submit', 'Send') { if ($cpus[$f] -ne '') { $vars[$cpuVars[$i]] = $cpus[$f] } else { $vars.Remove($cpuVars[$i]) }; $i++ }
        $vars['TIDEWALK_CPU_PLACEMENT'] = $place
    } else { note 'Cpu' 'Needs the Tuned set; the default set places nothing.' }

    if ($x) {
        if ($s.Picture -eq '1440') { $vars['TIDEWALK_NATIVE_1440P'] = '1' }
        if ($s.Picture -eq '1080to1440') {
            $vars['TIDEWALK_RENDER_1080P'] = '1'
            if ($s.Upscaler -ne 'off') { note 'Picture' 'with an upscaler the upscaler''s mode sets the picture size' }
        }
    } else { note 'Picture' 'Series X only (Series S draws 1920x1080, from 1280x720 or the DLSS mode''s size)' }

    if ($s.Upscaler -like 'dlss-*') {
        $mode = $s.Upscaler.Substring(5)
        if ($mode -eq 'dlaa' -and -not $x) { $mode = 'quality'; note 'Upscaler' 'DLAA does not work on Series S: Quality is used' }
        if ($mode -eq 'dlaa' -and $x -and $s.Picture -eq '4k') { note 'Upscaler' 'DLAA fits only the 2560x1440 picture; at 4K the program picks another mode' }
        $vars['TIDEWALK_DLSS'] = '1'; $vars['TIDEWALK_DLSS_MODE'] = $mode
        $vars['TIDEWALK_STREAMLINE_DIR'] = $(if ($slDir) { $slDir } else { $slWhere })
    } elseif ($s.Upscaler -eq 'fsr-title') {
        $vars['TIDEWALK_FSR_PATH'] = '1'; $vars['TIDEWALK_DLSS_MODE'] = 'quality'
        note 'Upscaler' 'the game''s own FidelityFX, 1280x720 up to 1920x1080'
    } elseif ($s.Upscaler -eq 'fsr-pc') {
        $vars['TIDEWALK_PC_FSR'] = '1'; $vars['TIDEWALK_DLSS_MODE'] = 'quality'
        $vars['TIDEWALK_FIDELITYFX_DIR'] = $(if ($fxPcDir) { $fxPcDir } else { $fxWhere })
        note 'Upscaler' 'experimental; made for the Series X profile on an AMD RDNA 4 card'
    }

    if ($s.FrameGen -ne 'off') {
        $times = $s.FrameGenX
        if ($s.FrameGen -eq 'dlss') {
            $vars['TIDEWALK_FRAMEGEN'] = '1'
            note 'FrameGenX' 'an RTX 40 card makes 2x; what it cannot make is cut back to what it can'
        } else {
            $vars['TIDEWALK_FSR_FRAMEGEN'] = $(if ($s.FrameGen -eq 'fsr4') { '4' } else { '1' })
            $vars['TIDEWALK_FIDELITYFX_DIR'] = $(if ($s.FrameGen -eq 'fsr4') { if ($fx4Dir) { $fx4Dir } else { $fxWhere } } elseif ($fx3Dir) { $fx3Dir } else { $fxWhere })
            if ($times -ne '2') { $times = '2'; note 'FrameGenX' 'FSR makes 2x only' }
        }
        $vars['TIDEWALK_FRAMEGEN_X'] = $times
        # A fifth of the card's texture room is left to frame generation (the same two lines as scripts\play-nvidia.ps1).
        $vars['TIDEWALK_TEXTURE_ROOM_PERCENT'] = '80'; $vars['TIDEWALK_FRAMEGEN_ROOM_RESERVE'] = '1'
        if ($s.FrameCap -eq 'title') { note 'FrameCap' 'the game''s 30 fps limit stays: generated frames come on top of it' }
    }

    if ($s.RayTracing -eq 'on') {
        $vars['TIDEWALK_BVH_BUILDER'] = '1'; $vars['TIDEWALK_BVH_INVERTED_MISS'] = '1'; $vars['TIDEWALK_BVH_COHERENT_GLC'] = '1'
        $vars['TIDEWALK_SHADER_LOOP_LIMIT_OF'] = 'caa78b8ca62bc3d6:32,28918b7150a7aad5:32'
        note 'RayTracing' 'real ray-traced shadows and reflections; very heavy'
    }

    switch ($s.FrameCap) {
        '60' { $vars['TIDEWALK_FRAME_INTERVAL_MS'] = '16.667' }
        'none' { $vars['TIDEWALK_FRAME_INTERVAL_MS'] = '0' }
        'custom' {
            $ms = 0.0
            if ([double]::TryParse($s.CapMs, [Globalization.NumberStyles]::Float, [Globalization.CultureInfo]::InvariantCulture, [ref]$ms) -and $ms -ge 0 -and $ms -le 1000) { $vars['TIDEWALK_FRAME_INTERVAL_MS'] = $s.CapMs.Trim() }
            else { $problems += "Frame rate limit: '$($s.CapMs)' is not milliseconds from 0 to 1000 (use a decimal point)" }
        }
    }
    if ($s.Mnk -eq 'on') { $vars['TIDEWALK_MNK'] = '1' }
    if ($s.Window -eq 'fullscreen') { $vars['TIDEWALK_FULLSCREEN'] = '1' }
    if ($s.Window -eq 'stretch') { $vars['TIDEWALK_FULLSCREEN'] = 'stretch' }

    # shortcut: values with spaces are not taken here; add quote handling when one is needed.
    foreach ($p in ($s.Extra -split '\s+' | Where-Object { $_ })) {
        if ($p -notmatch '^[A-Za-z_][A-Za-z0-9_]*=') { $problems += "Extra switches: '$p' is not NAME=value"; continue }
        $k, $v = $p -split '=', 2
        # These come from the boxes only, so the folder checks below cannot be bypassed.
        if ($k -in 'TIDEWALK_DATA_DIR', 'TIDEWALK_GAME_DIR', 'TIDEWALK_HOME') { $problems += "Extra switches: $k is set by its box (or the environment), not here"; continue }
        if ($v -eq '') { $vars.Remove($k) } else { $vars[$k] = $v }
    }

    if (-not $gameDir) { $problems += 'No game folder chosen. Pick the folder with your own copy of the title (the one that holds MicrosoftGame.config).' }
    elseif (-not (Test-Path -LiteralPath $gameDir -PathType Container)) { $problems += "The game folder $gameDir does not exist." }
    elseif (-not (Test-Path -LiteralPath (Join-Path $gameDir 'MicrosoftGame.config') -PathType Leaf)) { $problems += "$gameDir does not hold MicrosoftGame.config. Pick the folder with your own copy of the title." }
    else {
        $gameExe = Find-GameExe $gameDir
        if (-not $gameExe) { $problems += "No single game program (.exe) was found in $gameDir." }
    }
    if ($gameDir -match '[%"]' -or "$gameExe" -match '[%"]') { $problems += 'The game folder''s path contains a % or a quote mark; move your copy to a folder without one.' }
    if ($dataDir -notmatch '^([A-Za-z]:\\|\\\\)') { $problems += "Save folder: $dataDir is not a full path (like D:\Saves\tidewalk)" }
    elseif (Test-Inside $dataDir (Join-Path $twHome 'backups')) { $problems += "Save folder: $dataDir is inside the backups folder, which is copy-only; pick another folder" }
    elseif ($gameDir -and (Test-Inside $dataDir $gameDir)) { $problems += 'Save folder: it must not be inside the game folder (nothing is ever written there)' }
    if (-not $exePath) { $problems += $noExeText }
    elseif (-not (Test-Path -LiteralPath $exePath -PathType Leaf)) { $problems += "No $exePath. $noExeText" }
    elseif ("$exePath" -match '[%"]') { $problems += 'The path of tidewalk.exe contains a % or a quote mark; move it to a folder without one.' }

    $cmd = "`"$exePath`" run `"$gameExe`" --execute --console $($s.Console)"
    return @{ Env = $vars; Notes = $notes; Problems = $problems; Command = $cmd; GameExe = $gameExe; DataDir = $dataDir }
}

function Format-Run($s, $r) {
    $l = @("# working directory: $exeDir", $(if ($s.Log -eq 'on') { "# console log: $twHome\launcher-runs\play-<date>-<n>\console.txt" } else { '# console log: none (the output is not written)' }))
    if ($s.FrameStats -eq 'on') {
        $l += $(if ($pmMissing) { "# frame statistics: not recorded, $pmMissing" } else { "# frame statistics (hidden, stopped when the game exits): `"$pmExe`" $((Get-PmArgs "$twHome\launcher-runs\play-<date>-<n>" ([IO.Path]::GetFileName("$exePath"))) -join ' ')" })
    }
    foreach ($k in $r.Env.Keys) { $l += "$k=$($r.Env[$k])" }
    $l += $r.Command
    foreach ($c in $r.Notes.Keys) { foreach ($t in $r.Notes[$c]) { $l += "# note ($($labels[$c])): $t" } }
    foreach ($p in $r.Problems) { $l += "# PROBLEM (Play refuses): $p" }
    return $l -join "`r`n"
}

# A copy of the save folder to <home>\backups\play-<date>-<time>\ (never over an existing one). The source is only read.
# $say shows progress. Returns @{ Ok; Text }.
function Backup-Save($src, $say) {
    if (-not (Test-Path -LiteralPath $src -PathType Container)) { return @{ Ok = $true; Text = 'no backup needed (no save folder yet: a fresh start)' } }
    $src = [IO.Path]::GetFullPath($src).TrimEnd('\')
    $files = @(Get-ChildItem -LiteralPath $src -Recurse -Force -File -ErrorAction Stop)
    if ($files.Count -eq 0) { return @{ Ok = $true; Text = 'no backup needed (the save folder is empty: a fresh start)' } }
    $bytes = [int64]($files | Measure-Object Length -Sum).Sum
    $size = $(if ($bytes -lt 1GB) { '{0:N1} MB' -f ($bytes / 1MB) } else { '{0:N2} GB' -f ($bytes / 1GB) })
    $dest = "$twHome\backups\play-$(Get-Date -Format 'yyyy-MM-dd-HHmmss')"
    $free = $null; try { $free = (New-Object IO.DriveInfo ([IO.Path]::GetPathRoot([IO.Path]::GetFullPath($twHome)))).AvailableFreeSpace } catch { }
    if ($bytes -gt 20GB) { return @{ Ok = $false; Text = "backup skipped: the save folder holds $size (over 20 GB)" } }
    if ($null -ne $free -and $free -lt $bytes + 10GB) { return @{ Ok = $false; Text = "backup skipped: only $('{0:N0}' -f ($free / 1GB)) GB free where backups go ($twHome)" } }
    if (Test-Path -LiteralPath $dest) { return @{ Ok = $false; Text = "backup skipped: $dest exists already" } }
    & $say "backing up $size ($($files.Count) files) to $dest ..."
    # Copy only (no /MIR, /MOV or /PURGE): robocopy writes to the new folder alone.
    $null = & robocopy.exe $src $dest /E /COPY:DAT /DCOPY:T /XJ /R:1 /W:1 /NFL /NDL /NJH /NJS /NP
    $code = $LASTEXITCODE
    $got = @(Get-ChildItem -LiteralPath $dest -Recurse -Force -File -ErrorAction SilentlyContinue)
    $gotBytes = [int64]($got | Measure-Object Length -Sum).Sum
    if ($code -ge 8 -or $got.Count -ne $files.Count -or $gotBytes -ne $bytes) {
        return @{ Ok = $false; Text = "backup FAILED (robocopy $code, $($got.Count) of $($files.Count) files) in $dest" }
    }
    return @{ Ok = $true; Text = "backed up $size to $dest" }
}

# Starts $command hidden in $workDir with the environment $envs, its output to $log (empty: thrown away). Returns the cmd process.
function Start-Hidden($command, $log, $workDir, $envs) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $env:ComSpec
    # cmd only redirects: the program's console lines (stdout and stderr) go to the log.
    $target = $(if ($log) { "`"$log`"" } else { 'NUL' })
    $psi.Arguments = "/d /s /c `"$command > $target 2>&1`""
    $psi.WorkingDirectory = $workDir; $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    # A fresh copy of this window's environment, minus every TIDEWALK_* it may have inherited (the run's own are added).
    foreach ($k in @($psi.EnvironmentVariables.Keys)) { if ($k -like 'TIDEWALK_*') { $psi.EnvironmentVariables.Remove($k) } }
    foreach ($k in $envs.Keys) { $psi.EnvironmentVariables[$k] = [string]$envs[$k] }
    return [System.Diagnostics.Process]::Start($psi)
}

# Another copy of the program running (not one this window started) blocks a start: two fight for the card and the saves.
function Get-Foreign($exe) {
    $names = @('tidewalk'); if ($exe) { $names += [IO.Path]::GetFileNameWithoutExtension($exe) }
    return @(Get-Process -Name ($names | Select-Object -Unique) -ErrorAction SilentlyContinue)
}

# Starts the run $r of settings $s. $confirm($question) decides whether to go on without a backup.
# Returns @{ Ok; Text; Out; Process }.
function Start-Run($s, $r, $say, $confirm) {
    if ($r.Problems.Count) { return @{ Ok = $false; Text = "Not started: $($r.Problems -join ' ')" } }
    if ($script:lastStart -and -not $script:lastStart.HasExited) { return @{ Ok = $false; Text = 'Not started: the last start is still running.' } }
    if ((Get-Foreign $exePath).Count) { return @{ Ok = $false; Text = 'Not started: tidewalk is already running. Close it first; two copies at once fight over the graphics card and the saves.' } }
    $backup = 'no backup (switched off)'
    if ($s.Backup -eq 'on') {
        try { $b = Backup-Save $r.DataDir $say } catch { $b = @{ Ok = $false; Text = "backup FAILED: $($_.Exception.Message)" } }
        $backup = $b.Text
        if (-not $b.Ok -and -not (& $confirm "$($b.Text).`r`nStart without a backup?")) { return @{ Ok = $false; Text = "Not started: $($b.Text)" } }
    }
    # The run folder exists only when something is written into it: the log, or PresentMon's pm.csv.
    $day = Get-Date -Format 'yyyy-MM-dd'; $n = 1; $out = $null
    if ($s.Log -eq 'on' -or ($s.FrameStats -eq 'on' -and -not $pmMissing)) {
        while (Test-Path -LiteralPath "$twHome\launcher-runs\play-$day-$n") { $n++ }
        $out = "$twHome\launcher-runs\play-$day-$n"; [void](New-Item -ItemType Directory -Path $out -ErrorAction Stop)
    }
    try { $p = Start-Hidden $r.Command $(if ($s.Log -eq 'on') { "$out\console.txt" } else { '' }) $exeDir $r.Env } catch { return @{ Ok = $false; Text = "Not started: $($_.Exception.Message)" } }
    $script:lastStart = $p
    $stats = 'no frame statistics (switched off)'
    if ($s.FrameStats -eq 'on') {
        if ($pmMissing) { $stats = "no frame statistics: $pmMissing" }
        else {
            # cmd /c exits when the program does: its id is the game's for the stop helper.
            try { $fs = Start-FrameStats $out $p.Id ([IO.Path]::GetFileName("$exePath")); $stats = "frame statistics to $out\pm.csv (PresentMon pid $($fs.Pm.Id))" }
            catch { $stats = "frame statistics NOT started: $($_.Exception.Message)" }
        }
    }
    $text = "started $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss'); $backup; $stats`r`n# settings: $(($s.Keys | ForEach-Object { "$_=$($s[$_])" }) -join '; ')`r`n" + ((Format-Run $s $r) -replace 'play-<date>-<n>', "play-$day-$n")
    if ($out) { Set-Content -LiteralPath "$out\session.txt" -Value $text -Encoding UTF8 }
    return @{ Ok = $true; Text = "Started. $backup; $stats. $(if ($s.Log -eq 'on') { "Log: $out\console.txt" } else { 'No log written.' })"; Out = $out; Process = $p }
}

# Makes the host pipelines (shaders) ahead of play: `tidewalk.exe warm` with Play's environment plus TIDEWALK_HEAP_COLD=1.
# Output to launcher-runs\warm-<date>-<n>\warm.txt. Returns @{ Ok; Text; Log; Process }.
function Start-Warm($s, $r) {
    if ($r.Problems.Count) { return @{ Ok = $false; Text = "Not started: $($r.Problems -join ' ')" } }
    if ((Get-Foreign $exePath).Count) { return @{ Ok = $false; Text = 'Not started: tidewalk is already running (two at once fight over the graphics card).' } }
    $day = Get-Date -Format 'yyyy-MM-dd'; $n = 1
    while (Test-Path -LiteralPath "$twHome\launcher-runs\warm-$day-$n") { $n++ }
    $out = "$twHome\launcher-runs\warm-$day-$n"
    $envs = [ordered]@{}; foreach ($k in $r.Env.Keys) { $envs[$k] = $r.Env[$k] }; $envs['TIDEWALK_HEAP_COLD'] = '1'
    try {
        [void](New-Item -ItemType Directory -Path $out -ErrorAction Stop)
        $p = Start-Hidden "`"$exePath`" warm" "$out\warm.txt" $exeDir $envs
    } catch { return @{ Ok = $false; Text = "Not started: $($_.Exception.Message)" } }
    return @{ Ok = $true; Text = "Compiling shaders (cmd pid $($p.Id)); log $out\warm.txt"; Log = "$out\warm.txt"; Process = $p }
}

# What a warm's output $text says so far: @{ Of (pipelines to make, $null while naming); Made; Final (last line) }.
# Made comes from "warm progress made=N of=M secs=S" (once a second) or "N of M, S s" (every 1000).
function Read-Warm($text) {
    $t = $text -replace "\x1b\[[0-9;]*m", ''
    $w = @{ Of = $null; Made = 0; Final = $null }
    if ($t -match '(\d+) to make, \d+ processes') { $w.Of = [int]$Matches[1] }
    foreach ($m in [regex]::Matches($t, '(?m)^(?:warm progress made=(\d+) of=\d+ secs=\d+|(\d+) of \d+, \d+ s)\r?$')) { $w.Made = [int]"$($m.Groups[1].Value)$($m.Groups[2].Value)" }
    $fin = [regex]::Matches($t, '(?m)^\d+ made in [^\r\n]*'); if ($fin.Count) { $w.Final = $fin[$fin.Count - 1].Value }
    return $w
}

if ($DryRun) {
    $r = Resolve-Run $cfg
    Write-Output (Format-Run $cfg $r)
    exit $(if ($r.Problems.Count) { 2 } else { 0 })
}
if ($Play) {
    $r = Resolve-Run $cfg
    $res = Start-Run $cfg $r { param($t) Write-Host $t } { param($q) Write-Host "$q No: -Play never starts without the backup it was asked for (-Backup off skips it)."; $false }
    Write-Output $res.Text
    if (-not $res.Ok) { exit 2 }
    $game = $null
    $gameName = [IO.Path]::GetFileName("$exePath")
    for ($i = 0; $i -lt 30 -and -not $game; $i++) {
        Start-Sleep -Milliseconds 500
        $game = Get-CimInstance Win32_Process -Filter "ParentProcessId = $($res.Process.Id) AND Name = '$gameName'" -ErrorAction SilentlyContinue | Select-Object -First 1
    }
    Write-Output "run folder: $(if ($res.Out) { $res.Out } else { 'none (no log, no frame statistics)' })"
    Write-Output "cmd pid: $($res.Process.Id); $gameName pid: $(if ($game) { $game.ProcessId } else { 'not seen in 15 s' })"
    exit 0
}

# ---- the window
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
[System.Windows.Forms.Application]::EnableVisualStyles()
# Compact fixed-size "trainer" palette: near-black surfaces, one green accent, red reserved for refusal text.
$bg         = [System.Drawing.Color]::FromArgb(18, 20, 18)
$bgBar      = [System.Drawing.Color]::FromArgb(12, 14, 12)
$bgInput    = [System.Drawing.Color]::FromArgb(26, 30, 26)
$bgBtn      = [System.Drawing.Color]::FromArgb(24, 30, 24)
$bgBtnHover = [System.Drawing.Color]::FromArgb(34, 52, 36)
$bgBtnDown  = [System.Drawing.Color]::FromArgb(18, 38, 20)
$bgPlay     = [System.Drawing.Color]::FromArgb(22, 50, 26)
$bgSel      = [System.Drawing.Color]::FromArgb(30, 68, 36)
$accent     = [System.Drawing.Color]::FromArgb(57, 211, 83)
$accentDim  = [System.Drawing.Color]::FromArgb(38, 92, 48)
$fg         = [System.Drawing.Color]::FromArgb(216, 226, 216)
$fgMuted    = [System.Drawing.Color]::FromArgb(136, 152, 136)
$fgDim      = [System.Drawing.Color]::FromArgb(96, 110, 96)
$fgErr      = [System.Drawing.Color]::FromArgb(255, 102, 102)

$fontBody  = New-Object System.Drawing.Font 'Consolas', 8.5
$fontTitle = New-Object System.Drawing.Font 'Consolas', 11.5, ([System.Drawing.FontStyle]::Bold)
$fontSec   = New-Object System.Drawing.Font 'Consolas', 8, ([System.Drawing.FontStyle]::Bold)
$fontSmall = New-Object System.Drawing.Font 'Consolas', 8
$fontPlay  = New-Object System.Drawing.Font 'Consolas', 8.5, ([System.Drawing.FontStyle]::Bold)

$form = New-Object System.Windows.Forms.Form
$form.AutoScaleDimensions = New-Object System.Drawing.SizeF 96, 96
$form.AutoScaleMode = 'Dpi'
$form.FormBorderStyle = 'FixedSingle'
$form.MaximizeBox = $false
$form.Text = 'Tidewalk - Xbox emulator'
$form.Font = $fontBody
$form.BackColor = $bg
$form.ForeColor = $fg
$form.ClientSize = New-Object System.Drawing.Size 640, 516
$form.StartPosition = 'CenterScreen'

# Dock Z-order: Fill first, then Bottom, then Top so $panel sits cleanly between $header and $bar.
$panel = New-Object System.Windows.Forms.Panel
$panel.Dock = 'Fill'; $panel.AutoScroll = $false; $panel.BackColor = $bg; $panel.TabIndex = 0
$form.Controls.Add($panel)

$bar = New-Object System.Windows.Forms.Panel
$bar.Dock = 'Bottom'; $bar.Height = 110; $bar.BackColor = $bgBar; $bar.TabIndex = 1
$form.Controls.Add($bar)

$header = New-Object System.Windows.Forms.Panel
$header.Dock = 'Top'; $header.Height = 32; $header.BackColor = $bgBar; $header.TabStop = $false
$form.Controls.Add($header)
$hdrTitle = New-Object System.Windows.Forms.Label
$hdrTitle.Text = 'TIDEWALK'; $hdrTitle.Font = $fontTitle; $hdrTitle.ForeColor = $accent
$hdrTitle.SetBounds(12, 5, 96, 22); $header.Controls.Add($hdrTitle)
$hdrSub = New-Object System.Windows.Forms.Label
$hdrSub.Text = 'Xbox emulator'; $hdrSub.Font = $fontBody; $hdrSub.ForeColor = $fgMuted
$hdrSub.SetBounds(110, 9, 140, 18); $header.Controls.Add($hdrSub)
$hdrHint = New-Object System.Windows.Forms.Label
$hdrHint.Text = 'hover controls for help'; $hdrHint.Font = $fontSmall; $hdrHint.ForeColor = $fgDim
$hdrHint.TextAlign = 'MiddleRight'; $hdrHint.SetBounds(440, 9, 188, 16); $header.Controls.Add($hdrHint)
$hdrLine = New-Object System.Windows.Forms.Panel
$hdrLine.Dock = 'Bottom'; $hdrLine.Height = 1; $hdrLine.BackColor = $accent; $header.Controls.Add($hdrLine)

$tip = New-Object System.Windows.Forms.ToolTip
$tip.AutoPopDelay = 20000; $tip.InitialDelay = 300; $tip.ReshowDelay = 100; $tip.ShowAlways = $true
$combo = [ordered]@{}; $comboLabel = @{}
$script:blocked = @{}; $script:busy = $false

$brInput = New-Object System.Drawing.SolidBrush $bgInput
$brSel   = New-Object System.Drawing.SolidBrush $bgSel
$brBg    = New-Object System.Drawing.SolidBrush $bg
$brFg    = New-Object System.Drawing.SolidBrush $fg
$brDim   = New-Object System.Drawing.SolidBrush $fgDim

function Add-Label($text, $x, $y, $w, $h, $parent = $panel) {
    $l = New-Object System.Windows.Forms.Label
    $l.Text = $text; $l.ForeColor = $fg; $l.BackColor = $parent.BackColor
    $l.TextAlign = 'MiddleLeft'; $l.SetBounds($x, $y, $w, $h)
    $parent.Controls.Add($l); return $l
}
function Add-Section($title, $y) {
    $lw = [System.Windows.Forms.TextRenderer]::MeasureText($title, $fontSec).Width + 2
    $l = New-Object System.Windows.Forms.Label
    $l.Text = $title; $l.Font = $fontSec; $l.ForeColor = $accent; $l.BackColor = $bg
    $l.SetBounds(12, $y, $lw, 14); $panel.Controls.Add($l)
    $line = New-Object System.Windows.Forms.Panel
    $lx = 12 + $lw + 6
    $line.BackColor = $accentDim; $line.SetBounds($lx, $y + 7, 628 - $lx, 1); $panel.Controls.Add($line)
    return $l
}
function Style-Button($btn, $primary = $false) {
    $btn.FlatStyle = 'Flat'
    $btn.BackColor = $(if ($primary) { $bgPlay } else { $bgBtn })
    $btn.ForeColor = $(if ($primary) { $accent } else { $fg })
    $btn.FlatAppearance.BorderSize = 1
    $btn.FlatAppearance.BorderColor = $(if ($primary) { $accent } else { $accentDim })
    $btn.FlatAppearance.MouseOverBackColor = $bgBtnHover
    $btn.FlatAppearance.MouseDownBackColor = $bgBtnDown
    if ($primary) { $btn.Font = $fontPlay }
}
function Style-TextBox($tb) {
    $tb.BorderStyle = 'FixedSingle'; $tb.BackColor = $bgInput; $tb.ForeColor = $fg
}

$drawItem = {
    param($sender, $e)
    if ($e.Index -lt 0) { return }
    $isDisabled = [bool]($e.State -band [System.Windows.Forms.DrawItemState]::Disabled)
    $isSelected = [bool]($e.State -band [System.Windows.Forms.DrawItemState]::Selected)
    $isGrey = $script:blocked.ContainsKey("$($sender.Tag):$($opts[$sender.Tag][$e.Index][0])")
    $bgBrush = if ($isDisabled) { $brBg } elseif ($isSelected) { $brSel } else { $brInput }
    $e.Graphics.FillRectangle($bgBrush, $e.Bounds)
    $fgBrush = if ($isDisabled -or $isGrey) { $brDim } else { $brFg }
    $e.Graphics.DrawString([string]$sender.Items[$e.Index], $e.Font, $fgBrush, $e.Bounds.X + 2, $e.Bounds.Y + 1)
}
function Add-Combo($name, $labelText, $lx, $lw, $cx, $cw, $y, $dropW) {
    $lbl = Add-Label $labelText $lx $y $lw 21
    $c = New-Object System.Windows.Forms.ComboBox
    $c.DropDownStyle = 'DropDownList'; $c.DrawMode = 'OwnerDrawFixed'; $c.FlatStyle = 'Flat'
    $c.ItemHeight = 15; $c.BackColor = $bgInput; $c.ForeColor = $fg; $c.Tag = $name
    $c.DropDownWidth = $dropW
    $c.SetBounds($cx, $y, $cw, 21)
    foreach ($o in $opts[$name]) { [void]$c.Items.Add($o[1]) }
    $c.Add_DrawItem($drawItem)
    $c.Add_SelectedIndexChanged({ Update-Window })
    $panel.Controls.Add($c); $combo[$name] = $c; $comboLabel[$name] = $lbl
    $tip.SetToolTip($c, $help[$name]); $tip.SetToolTip($lbl, $help[$name])
}

[void](Add-Section 'SETTINGS' 4)
Add-Combo 'Console'    'Console'          12 112 126  96  20  96
Add-Combo 'Preset'     'Settings set'    230  94 326 302  20 440
Add-Combo 'Picture'    'Picture size'     12 112 126 180  44 240
Add-Combo 'RayTracing' 'Ray tracing'     316  96 414 214  44 220
Add-Combo 'Upscaler'   'Upscaler'         12 112 126 180  68 310
Add-Combo 'Window'     'Window'          316  96 414 214  68 214
Add-Combo 'FrameGen'   'Frame generation' 12 112 126 180  92 280
Add-Combo 'FrameGenX'  'Frames / real'   316  96 414  72  92  72
Add-Combo 'FrameCap'   'Frame rate limit' 12 112 126 180 116 230
$capBox = New-Object System.Windows.Forms.TextBox
Style-TextBox $capBox; $capBox.SetBounds(316, 116, 64, 21); $capBox.Add_TextChanged({ Update-Window }); $panel.Controls.Add($capBox)
$capUnit = Add-Label 'ms' 384 116 24 21
$capTip = "$($help.FrameCap) Milliseconds per frame (0 to 1000, use a decimal point)."
$tip.SetToolTip($capBox, $capTip); $tip.SetToolTip($capUnit, $capTip)
Add-Combo 'Cpu'        'CPU placement'    12 112 126 180 140 230
# Manual's boxes: shown for Manual only (Update-Window).
$cpuBox = [ordered]@{}; $cpuManual = @(); $bx = 314
$cpuManualTip = 'Manual processor placement: a hex mask of logical processors (like ffffc000), then one processor number each (0 to 63); empty means not pinned.'
foreach ($f in @('Own', 'ours', 36, 72), @('Submit', 'submit', 50, 32), @('Send', 'send', 36, 32)) {
    $cl = Add-Label $f[1] $bx 140 $f[2] 21; $tip.SetToolTip($cl, $cpuManualTip); $cpuManual += $cl; $bx += $f[2] + 2
    $t = New-Object System.Windows.Forms.TextBox
    Style-TextBox $t; $t.SetBounds($bx, 140, $f[3], 21); $t.Add_TextChanged({ Update-Window }); $panel.Controls.Add($t)
    $tip.SetToolTip($t, $cpuManualTip)
    $cpuBox[$f[0]] = $t; $cpuManual += $t; $bx += $f[3] + 6
}

[void](Add-Section 'FOLDERS AND OPTIONS' 168)
# Folders: the game's (picked once, remembered) and the save folder.
function Add-FolderRow($label, $helpText, $pickText, $y) {
    $lbl = Add-Label $label 12 $y 112 21
    $box = New-Object System.Windows.Forms.TextBox
    Style-TextBox $box; $box.SetBounds(126, $y, 414, 21); $box.Add_TextChanged({ Update-Window }); $panel.Controls.Add($box)
    $btn = New-Object System.Windows.Forms.Button
    $btn.Text = 'Browse...'; Style-Button $btn; $btn.SetBounds(546, $y - 1, 82, 22); $panel.Controls.Add($btn)
    $btn.Tag = @{ Box = $box; Text = $pickText }
    $btn.Add_Click({
        $d = New-Object System.Windows.Forms.FolderBrowserDialog
        $d.Description = $this.Tag.Text
        if ($this.Tag.Box.Text -and (Test-Path -LiteralPath $this.Tag.Box.Text)) { $d.SelectedPath = $this.Tag.Box.Text }
        if ($d.ShowDialog() -eq 'OK') { $this.Tag.Box.Text = $d.SelectedPath }
    })
    $tip.SetToolTip($lbl, $helpText); $tip.SetToolTip($box, $helpText); $tip.SetToolTip($btn, $helpText)
    return $box
}
$gameBox = Add-FolderRow 'Game folder' 'Your own copy of the title: the folder that holds MicrosoftGame.config. It is only read, never changed.' 'Pick the folder that holds your title''s MicrosoftGame.config' 185
$dataBox = Add-FolderRow 'Save folder' "Where the game keeps its saves. Leave empty for the program's own folder ($twHome\data)." 'Pick the folder for the game''s saves (not the game folder)' 209

function Add-Check($text, $tipText, $x, $y, $w) {
    $cb = New-Object System.Windows.Forms.CheckBox
    $cb.Text = $text; $cb.FlatStyle = 'Flat'; $cb.UseVisualStyleBackColor = $false
    $cb.BackColor = $bg; $cb.ForeColor = $fg
    $cb.SetBounds($x, $y, $w, 19); $cb.Add_CheckedChanged({ Update-Window })
    $tip.SetToolTip($cb, $tipText); $panel.Controls.Add($cb); return $cb
}
$backupBox = Add-Check 'Copy the save folder before starting' "Copies the save folder to $twHome\backups before starting; the original is never changed. Skipped, with a question, if the folder holds over 20 GB or the disk is nearly full. Never overwrites a backup." 12 235 300
$logBox    = Add-Check 'Write a log (for bug reports)' 'Off: the game''s output is not written to disk. On: console.txt in a new run folder; attach it to a bug report.' 316 235 312
$statsText = $(if ($pmMissing) { 'Record frame statistics (no PresentMon)' } else { 'Record frame statistics' })
$statsTip  = $(if ($pmMissing) { "Why not: $pmMissing." } else { 'PresentMon runs hidden, writes pm.csv into the run folder, and stops when the game ends.' })
$statsBox  = Add-Check $statsText $statsTip 12 256 300
if ($pmMissing) { $statsBox.Enabled = $false }
$mnkBox    = Add-Check 'Keyboard and mouse' 'On: you can play with keyboard and mouse. Off: pads only.' 316 256 312

$extraLbl = Add-Label 'Extra switches' 12 279 112 21
$extraBox = New-Object System.Windows.Forms.TextBox
Style-TextBox $extraBox; $extraBox.SetBounds(126, 279, 502, 21)
$extraBox.Add_TextChanged({ Update-Window }); $panel.Controls.Add($extraBox)
$extraTip = 'For experts: settings as NAME=value, separated by spaces (docs\launcher.md). NAME= alone removes a setting.'
$tip.SetToolTip($extraLbl, $extraTip); $tip.SetToolTip($extraBox, $extraTip)

$previewSec = Add-Section 'WHAT WILL RUN' 306
$preview = New-Object System.Windows.Forms.TextBox
$preview.Multiline = $true; $preview.ReadOnly = $true; $preview.ScrollBars = 'Vertical'; $preview.WordWrap = $true
$preview.Font = $fontSmall; $preview.BorderStyle = 'FixedSingle'; $preview.BackColor = $bgBar; $preview.ForeColor = $fgMuted
$preview.SetBounds(12, 322, 616, 46); $panel.Controls.Add($preview)
$previewTip = 'The environment variables and command line that Play will run.'
$tip.SetToolTip($previewSec, $previewTip); $tip.SetToolTip($preview, $previewTip)

# Bottom bar: shader compile progress, red refusal reason, buttons, status.
$barLine = New-Object System.Windows.Forms.Panel
$barLine.Dock = 'Top'; $barLine.Height = 1; $barLine.BackColor = $accentDim; $bar.Controls.Add($barLine)
$warmTip = 'Compile shaders: makes the host pipelines ahead of play, so the first minutes stutter less.'
$warmBar = New-Object System.Windows.Forms.ProgressBar
$warmBar.SetBounds(12, 8, 164, 16); $warmBar.Maximum = 1000; $bar.Controls.Add($warmBar)
$warmCancel = New-Object System.Windows.Forms.Button
$warmCancel.Text = 'Cancel'; Style-Button $warmCancel; $warmCancel.SetBounds(182, 5, 68, 22); $warmCancel.Enabled = $false; $bar.Controls.Add($warmCancel)
$warmText = New-Object System.Windows.Forms.Label
$warmText.Text = 'Shaders: ready'; $warmText.ForeColor = $fgMuted; $warmText.BackColor = $bgBar; $warmText.AutoEllipsis = $true
$warmText.SetBounds(256, 7, 372, 18); $bar.Controls.Add($warmText)
$tip.SetToolTip($warmBar, $warmTip); $tip.SetToolTip($warmText, $warmTip)
$tip.SetToolTip($warmCancel, 'Stop shader compilation. The next compile goes on where this one stopped.')

$problemText = New-Object System.Windows.Forms.Label
$problemText.SetBounds(12, 29, 616, 26); $problemText.ForeColor = $fgErr; $problemText.BackColor = $bgBar; $problemText.AutoEllipsis = $true
$bar.Controls.Add($problemText)

$buttons = @{}
$btnSpecs = @(
    @('Play',            12,  100, $true,  'Start the game with the current settings.'),
    @('Compile shaders', 120, 144, $false, $warmTip),
    @('Copy command',    272, 120, $false, 'Copy the environment variables and command line to the clipboard.'),
    @('Save settings',   400, 124, $false, "Save the current settings to $jsonPath.")
)
$ti = 0
foreach ($spec in $btnSpecs) {
    $btn = New-Object System.Windows.Forms.Button
    $btn.Text = $spec[0]; Style-Button $btn $spec[3]
    $btn.SetBounds($spec[1], 58, $spec[2], 26); $btn.TabIndex = $ti; $ti++
    $tip.SetToolTip($btn, $spec[4]); $bar.Controls.Add($btn); $buttons[$spec[0]] = $btn
}
$warmCancel.TabIndex = $ti

$status = New-Object System.Windows.Forms.Label
$status.ForeColor = $fgMuted; $status.BackColor = $bgBar; $status.AutoEllipsis = $true
$status.SetBounds(12, 88, 616, 18); $bar.Controls.Add($status)

function Get-Window {
    $s = [ordered]@{}; foreach ($k in $cfg.Keys) { $s[$k] = $cfg[$k] }
    foreach ($name in $combo.Keys) { $i = $combo[$name].SelectedIndex; $s[$name] = $opts[$name][$(if ($i -lt 0) { 0 } else { $i })][0] }
    $s.CapMs = $capBox.Text; $s.GameDir = $gameBox.Text.Trim(); $s.DataDir = $dataBox.Text.Trim(); $s.Extra = $extraBox.Text
    $s.Backup = $(if ($backupBox.Checked) { 'on' } else { 'off' })
    $s.FrameStats = $(if ($statsBox.Checked) { 'on' } else { 'off' })
    $s.Log = $(if ($logBox.Checked) { 'on' } else { 'off' })
    $s.Mnk = $(if ($mnkBox.Checked) { 'on' } else { 'off' })
    # Kept only for Manual: Auto's are worked out on the PC that starts the game.
    foreach ($f in $cpuBox.Keys) { $s["Cpu$f"] = $(if ($s.Cpu -eq 'manual') { $cpuBox[$f].Text.Trim() } else { '' }) }
    return $s
}
function Update-Window {
    if ($script:busy) { return }
    $script:busy = $true
    try {
        # A choice that became impossible (files missing, other console, other upscaler) goes back to the first one.
        foreach ($pass in 1..3) {
            $s = Get-Window; $script:blocked = Get-Blocked $s; $moved = $false
            foreach ($name in $combo.Keys) { if ($script:blocked.ContainsKey("${name}:$($s[$name])")) { $combo[$name].SelectedIndex = 0; $moved = $true } }
            if (-not $moved) { break }
        }
        $combo.Picture.Enabled = $s.Console -eq 'series-x'
        $combo.FrameGenX.Enabled = $s.FrameGen -eq 'dlss'
        $capBox.Enabled = $s.FrameCap -eq 'custom'
        $combo.Cpu.Enabled = $s.Preset -eq 'tuned'
        $manual = $s.Cpu -eq 'manual' -and $s.Preset -eq 'tuned'
        foreach ($c in $cpuManual) { $c.Visible = $manual }
        $script:run = Resolve-Run $s
        foreach ($name in $combo.Keys) {
            $why = @($script:blocked.Keys | Where-Object { $_ -like "${name}:*" } | ForEach-Object { $script:blocked[$_] } | Sort-Object -Unique)
            if ($script:run.Notes.Contains($name)) { $why = @($script:run.Notes[$name]) + $why }
            $tipText = "$($labels[$name]): $($help[$name])"
            if ($why.Count) { $tipText += "`r`n" + ($why -join "`r`n") }
            $tip.SetToolTip($combo[$name], $tipText)
            $tip.SetToolTip($comboLabel[$name], $tipText)
            $combo[$name].Invalidate()
        }
        $preview.Text = Format-Run $s $script:run
        $problemText.Text = $(if ($script:run.Problems.Count) { "Play is greyed out: $($script:run.Problems[0])" } else { '' })
        $tip.SetToolTip($problemText, ($script:run.Problems -join "`r`n"))
        $canStart = $script:run.Problems.Count -eq 0 -and -not (Test-Warming)
        $buttons.Play.Enabled = ($buttons.'Compile shaders'.Enabled = $canStart)
        $buttons.Play.FlatAppearance.BorderColor = $(if ($canStart) { $accent } else { $accentDim })
        $script:shown = $s
    } finally { $script:busy = $false }
}

$buttons.'Copy command'.Add_Click({ [System.Windows.Forms.Clipboard]::SetText($preview.Text); $status.Text = 'Copied.'; $tip.SetToolTip($status, $status.Text) })
$buttons.'Save settings'.Add_Click({
    try {
        [void](New-Item -ItemType Directory -Path $twHome -Force)
        $script:shown | ConvertTo-Json | Set-Content -LiteralPath $jsonPath -Encoding UTF8
        $status.Text = "Saved to $jsonPath"
    } catch { $status.Text = "Not saved: $($_.Exception.Message)" }
    $tip.SetToolTip($status, $status.Text)
})
$buttons.Play.Add_Click({
    $buttons.Play.Enabled = $false; $form.Cursor = 'WaitCursor'
    try {
        $say = { param($t) $status.Text = $t; $status.Refresh() }
        $ask = { param($q) [System.Windows.Forms.MessageBox]::Show($form, $q, 'Backup', 'YesNo', 'Warning') -eq 'Yes' }
        $res = Start-Run $script:shown $script:run $say $ask
        $status.Text = $res.Text; $tip.SetToolTip($status, $res.Text)
    } finally { $form.Cursor = 'Default'; Update-Window }
})

# ---- Compile shaders: `tidewalk.exe warm` hidden; a timer reads its log for the progress row.
$script:warm = $null
function Test-Warming { return [bool]($script:warm -and -not $script:warm.Process.HasExited) }
function Format-Min($sec) { if ($sec -lt 90) { return '{0:N0} s' -f $sec } else { return '{0:N0} min' -f ($sec / 60) } }
$warmTimer = New-Object System.Windows.Forms.Timer
$warmTimer.Interval = 500
$warmTimer.Add_Tick({
    $w = $script:warm; if (-not $w) { return }
    $ended = $w.Process.HasExited
    # Only what was added since the last tick (naming logs megabytes): whole lines, the rest waits for the next tick.
    $chunk = ''
    try {
        $f = [IO.File]::Open($w.Log, 'Open', 'Read', 'ReadWrite')
        try {
            [void]$f.Seek($w.Pos, 'Begin'); $buf = New-Object byte[] ([Math]::Max(0, $f.Length - $w.Pos))
            $n = $f.Read($buf, 0, $buf.Length); $w.Pos += $n; $chunk = [Text.Encoding]::UTF8.GetString($buf, 0, $n)
        } finally { $f.Dispose() }
    } catch { }
    $text = $w.Tail + $chunk; $cut = $(if ($ended) { $text.Length } else { $text.LastIndexOf("`n") + 1 })
    $w.Tail = $text.Substring($cut); $text = $text.Substring(0, $cut)
    $p = Read-Warm $text
    if ($null -ne $p.Of) { $w.Of = $p.Of }; if ($p.Made) { $w.Made = $p.Made }; if ($p.Final) { $w.Final = $p.Final }
    $lines = @($text -replace "\x1b\[[0-9;]*m", '' -split "`r?`n" | Where-Object { $_.Trim() }); if ($lines.Count) { $w.Last = $lines[-1] }
    $p = $w
    $secs = $w.Clock.Elapsed.TotalSeconds
    if ($null -ne $p.Of -and -not $w.Making) { $w.Making = $secs }
    if ($ended) {
        $warmTimer.Stop(); $warmCancel.Enabled = $false; $form.Cursor = 'Default'
        if ($w.Cancelled) { $warmText.Text = "Cancelled after $(Format-Min $secs) (the next compile goes on where this one stopped)." }
        elseif ($p.Final) { $warmBar.Style = 'Continuous'; $warmBar.Value = 1000; $warmText.Text = "Done: $($p.Final)" }
        else { $warmText.Text = "Ended (exit code $($w.Process.ExitCode)): $(if ($w.Last) { $w.Last } else { 'no output' })" }
        $tip.SetToolTip($warmText, "$($warmText.Text)`r`nlog: $($w.Log)")
        Update-Window
        return
    }
    if ($null -eq $p.Of) {
        $warmBar.Style = 'Marquee'
        $warmText.Text = "Step 1 of 2, naming the pipelines: $(Format-Min $secs)"
    } elseif ($p.Of -eq 0) {
        $warmBar.Style = 'Continuous'; $warmBar.Value = 1000
        $warmText.Text = 'Step 2 of 2: nothing to make, finishing'
    } else {
        $warmBar.Style = 'Continuous'; $warmBar.Value = [Math]::Min(1000, [int](1000 * $p.Made / $p.Of))
        $left = $(if ($p.Made -gt 0 -and $secs - $w.Making -ge 10) { ", about $(Format-Min (($p.Of - $p.Made) * ($secs - $w.Making) / $p.Made)) left" } else { '' })
        $warmText.Text = "Step 2 of 2, making: made $($p.Made) of $($p.Of)$left ($(Format-Min $secs) in all)"
    }
})
$buttons.'Compile shaders'.Add_Click({
    $res = Start-Warm $script:shown $script:run
    $status.Text = $res.Text; $tip.SetToolTip($status, $res.Text)
    if (-not $res.Ok) { return }
    $script:warm = @{ Process = $res.Process; Log = $res.Log; Clock = [Diagnostics.Stopwatch]::StartNew(); Making = $null; Cancelled = $false
        Pos = 0; Tail = ''; Of = $null; Made = 0; Final = $null; Last = $null }
    $warmBar.Value = 0; $warmBar.Style = 'Marquee'; $warmText.Text = 'Starting'; $warmCancel.Enabled = $true
    $form.Cursor = 'AppStarting'
    Update-Window
    $warmTimer.Start()
})
# Kills cmd, tidewalk.exe warm and its worker processes (the whole tree). A warm goes on where it was stopped.
function Stop-Warm {
    if (-not (Test-Warming)) { return }
    $script:warm.Cancelled = $true
    & taskkill.exe /T /F /PID $script:warm.Process.Id 2>&1 | Out-Null
    [void]$script:warm.Process.WaitForExit(10000)
}
$warmCancel.Add_Click({ $warmText.Text = 'Cancelling'; Stop-Warm })
# Closing the window stops a warm: nothing is left running hidden that cannot be cancelled.
$form.Add_FormClosing({ Stop-Warm })

# The saved settings into the window.
$script:busy = $true
foreach ($name in $combo.Keys) {
    $i = 0; for ($j = 0; $j -lt $opts[$name].Count; $j++) { if ($opts[$name][$j][0] -eq $cfg[$name]) { $i = $j } }
    $combo[$name].SelectedIndex = $i
}
$capBox.Text = $cfg.CapMs; $gameBox.Text = $cfg.GameDir; $dataBox.Text = $cfg.DataDir; $extraBox.Text = $cfg.Extra
$logBox.Checked = $cfg.Log -eq 'on'; $mnkBox.Checked = $cfg.Mnk -ne 'off'
$backupBox.Checked = $cfg.Backup -ne 'off'; $statsBox.Checked = ($cfg.FrameStats -ne 'off') -and -not $pmMissing
# Manual's boxes: the saved ones, or what Auto works out on this PC (read only when the tuned set is picked).
$saved3 = "$($cfg.CpuOwn)$($cfg.CpuSubmit)$($cfg.CpuSend)" -ne ''
foreach ($f in $cpuBox.Keys) { $cpuBox[$f].Text = $(if ($saved3) { $cfg["Cpu$f"] } elseif ($cfg.Preset -eq 'tuned' -and (Get-AutoCpus)) { (Get-AutoCpus)[$f] } else { '' }) }
$script:busy = $false
Update-Window

if ($Check) {
    # Self-check: the rules that must not rot.
    $t = [ordered]@{}; foreach ($k in $def.Keys) { $t[$k] = $def[$k] }
    $tmp = Join-Path ([IO.Path]::GetTempPath()) "launcher-check-$PID"
    $dir = Join-Path $tmp 'game'; $save = Join-Path $tmp 'save'
    [void](New-Item -ItemType Directory -Path $dir -Force); [void](New-Item -ItemType Directory -Path $save -Force)
    try {
        $t.DataDir = $save
        if (-not ((Resolve-Run $t).Problems -match 'No game folder')) { throw 'self-check: an empty game folder was accepted' }
        $t.GameDir = $dir
        if (-not ((Resolve-Run $t).Problems -match 'MicrosoftGame.config')) { throw 'self-check: a folder without MicrosoftGame.config was accepted' }
        Set-Content -LiteralPath (Join-Path $dir 'MicrosoftGame.config') -Value '' -Encoding ASCII
        if (-not ((Resolve-Run $t).Problems -match 'No single game program')) { throw 'self-check: a folder without a program was accepted' }
        Set-Content -LiteralPath (Join-Path $dir 'game.exe') -Value '' -Encoding ASCII
        if ((Find-GameExe $dir) -ne (Join-Path $dir 'game.exe')) { throw 'self-check: the only .exe was not found' }
        Set-Content -LiteralPath (Join-Path $dir 'other.exe') -Value '' -Encoding ASCII
        if (Find-GameExe $dir) { throw 'self-check: two programs and no manifest name was guessed' }
        Set-Content -LiteralPath (Join-Path $dir 'MicrosoftGame.config') -Value '<Game><ExecutableList><Executable Name="other.exe" Id="Game"/></ExecutableList></Game>' -Encoding ASCII
        if ((Find-GameExe $dir) -ne (Join-Path $dir 'other.exe')) { throw 'self-check: the program named in MicrosoftGame.config was not found' }
        Remove-Item -LiteralPath (Join-Path $dir 'other.exe')
        Set-Content -LiteralPath (Join-Path $dir 'MicrosoftGame.config') -Value '' -Encoding ASCII
        $okRun = Resolve-Run $t
        $sEnv = $okRun.Env; $t.Console = 'series-x'; $xEnv = (Resolve-Run $t).Env; $t.Console = 'series-s'
        if ($sEnv.Contains('TIDEWALK_THIN') -or $sEnv.Contains('TIDEWALK_CPU_PLACEMENT')) { throw 'self-check: the default set carries tuned switches' }
        if ($okRun.Command -notmatch ' run ".*game\.exe" --execute --console series-s$') { throw "self-check: command line: $($okRun.Command)" }
        if ($sEnv['TIDEWALK_MNK'] -ne '1' -or $sEnv.Contains('TIDEWALK_FRAME_INTERVAL_MS') -eq $false) { throw 'self-check: defaults lack TIDEWALK_MNK=1 or the frame limit' }
        if ($def.Log -ne 'off' -or $def.FrameStats -ne 'off' -or $def.FrameCap -ne 'none') { throw 'self-check: log, frame statistics and frame limit must default to off' }
        $t.Mnk = 'off'; if ((Resolve-Run $t).Env.Contains('TIDEWALK_MNK')) { throw 'self-check: Mnk off still sets TIDEWALK_MNK' }; $t.Mnk = 'on'
        $t.Preset = 'tuned'
        $sEnv = (Resolve-Run $t).Env; $t.Console = 'series-x'; $xEnv = (Resolve-Run $t).Env; $t.Console = 'series-s'
        if (-not ($sEnv.Contains('TIDEWALK_RETIRE_BATCH') -and $sEnv['TIDEWALK_SLOT_REFS'] -eq 'list')) { throw 'self-check: Series S tuned lacks RETIRE_BATCH / SLOT_REFS' }
        if ($xEnv.Contains('TIDEWALK_RETIRE_BATCH') -or $xEnv.Contains('TIDEWALK_SLOT_REFS')) { throw 'self-check: Series X tuned has RETIRE_BATCH / SLOT_REFS' }
        # The save folder: never a backup, never inside the game folder, never relative.
        foreach ($d in "$twHome\backups\x", "$twHome\backups", "$twHome\x\..\backups\y", (Join-Path $dir 'saves'), 'relative\folder') {
            $t.DataDir = $d; if (-not ((Resolve-Run $t).Problems -match 'Save folder')) { throw "self-check: save folder '$d' was accepted" }
        }
        $t.DataDir = $save
        foreach ($e in "TIDEWALK_DATA_DIR=$save", 'TIDEWALK_HOME=C:\x', 'TIDEWALK_GAME_DIR=C:\x', 'noequals') {
            $t.Extra = $e; if (-not ((Resolve-Run $t).Problems -match 'Extra switches')) { throw "self-check: extra '$e' was accepted" }
        }
        $t.Extra = 'TIDEWALK_SEND_GATE= TIDEWALK_X=a&calc'; $e2 = (Resolve-Run $t).Env
        if ($e2.Contains('TIDEWALK_SEND_GATE') -or $e2['TIDEWALK_X'] -ne 'a&calc') { throw 'self-check: extra add / remove failed' }
        if ((Resolve-Run $t).Command -match 'calc') { throw 'self-check: an extra switch reached the command line' }
        $t.Extra = ''
        # Processor placement: the rule on made-up processors, then the three choices on this PC.
        $l = Get-CpuLayout 1 (0..31) (@(0) * 32)
        if ("$($l.Own) $($l.Submit) $($l.Send)" -ne 'ffffc000 14 15') { throw "self-check: 32 alike gave $($l.Own) $($l.Submit) $($l.Send)" }
        $l = Get-CpuLayout 1 (0..23) (@(0) * 24)
        if ("$($l.Own) $($l.Submit) $($l.Send)" -ne 'ffc000 14 15') { throw "self-check: 24 alike gave $($l.Own) $($l.Submit) $($l.Send)" }
        foreach ($case in @(1, (0..15), (@(0) * 16)), @(1, (0..3), (@(0) * 4)), @(1, (0..31), (@(1) * 16 + @(0) * 16)), @(2, (0..31), (@(0) * 32))) {
            $l = Get-CpuLayout $case[0] $case[1] $case[2]
            if ("$($l.Own)$($l.Submit)$($l.Send)" -ne '' -or -not $l.Why) { throw "self-check: $($case[1].Count) processors in $($case[0]) groups were pinned: $($l.Own)" }
        }
        $three = { param($e) ($cpuVars | ForEach-Object { "$($e[$_])" }) -join ' ' }
        $a = Get-AutoCpus
        $want = $(if ($a -and $a.Own) { "$($a.Own) $($a.Submit) $($a.Send)" } else { '  ' }); $wantMode = $(if ($a -and $a.Own) { 'auto' } else { 'off' })
        if ((& $three $sEnv) -ne $want -or $sEnv['TIDEWALK_CPU_PLACEMENT'] -ne $wantMode) { throw "self-check: Auto gave '$(& $three $sEnv)' / $($sEnv['TIDEWALK_CPU_PLACEMENT']), not '$want' / $wantMode" }
        $t.Cpu = 'off'; $e3 = (Resolve-Run $t).Env
        if ((& $three $e3) -ne '  ' -or $e3['TIDEWALK_CPU_PLACEMENT'] -ne 'off') { throw 'self-check: Off left a processor variable' }
        $t.Cpu = 'manual'; $t.CpuOwn = 'ff00'; $t.CpuSubmit = '8'; $t.CpuSend = ''; $e3 = (Resolve-Run $t).Env
        if ((& $three $e3) -ne 'ff00 8 ' -or $e3['TIDEWALK_CPU_PLACEMENT'] -ne 'manual') { throw "self-check: Manual gave '$(& $three $e3)'" }
        foreach ($bad in @('xyz', '8', '9'), @('ff', '64', ''), @('ff', '8', '8')) {
            $t.CpuOwn, $t.CpuSubmit, $t.CpuSend = $bad
            if (-not ((Resolve-Run $t).Problems -match 'Processor placement')) { throw "self-check: manual '$($bad -join ' ')' was accepted" }
        }
        # A save folder that holds files: the backup is a copy and the original stays.
        Set-Content -LiteralPath (Join-Path $save 'a.txt') -Value 'x'
        $before = (Get-ChildItem -LiteralPath $save -Recurse -File | Measure-Object).Count
        # An empty or missing save folder: no question, no empty backup folder.
        $eb = Backup-Save (Join-Path $tmp 'nothing') { }
        if (-not $eb.Ok -or $eb.Text -notmatch 'fresh start') { throw "self-check: missing save folder: $($eb.Text)" }
        if ($before -ne 1) { throw 'self-check: test setup' }
        # The warm's output: naming, the every-1000 line, the once-a-second line, the final line.
        if ($null -ne (Read-Warm 'x').Of) { throw 'self-check: warm naming read as making' }
        $wt = "93907 pipelines known, 93907 to warm, named in 36.9 s (0 have no host pipeline here); 1 made before by what is in them (ab, on c), 0 the same as another, 0 bad; 4100 to make, 21 processes`r`n1000 of 4100, 50 s`r`n"
        $w1 = Read-Warm $wt
        if ($w1.Of -ne 4100 -or $w1.Made -ne 1000 -or $w1.Final) { throw "self-check: warm output read as $($w1.Of) / $($w1.Made)" }
        $w2 = Read-Warm ($wt + "$([char]27)[0mwarm progress made=1234 of=4100 secs=61`r`n4100 made in 116 s (0 have no host pipeline, 0 ended their process); ms each: median 1.0`r`n")
        if ($w2.Made -ne 1234 -or $w2.Final -notlike '4100 made in 116 s (*median 1.0') { throw "self-check: new warm output read as $($w2.Made) / $($w2.Final)" }
    } finally { Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue }
    # Compact no-scroll layout: fixed size, AutoScroll off, and every control inside its parent's client area.
    if ($panel.AutoScroll) { throw 'self-check: panel has AutoScroll on' }
    if ($form.FormBorderStyle -ne 'FixedSingle' -or $form.MaximizeBox) { throw "self-check: window is resizable ($($form.FormBorderStyle), MaximizeBox=$($form.MaximizeBox))" }
    $form.PerformLayout()
    function Test-Bounds($parent) {
        $cw = $parent.ClientSize.Width; $ch = $parent.ClientSize.Height
        foreach ($c in $parent.Controls) {
            if ($c.Left -lt 0 -or $c.Top -lt 0 -or $c.Right -gt $cw -or $c.Bottom -gt $ch) {
                throw "self-check: $($c.GetType().Name) '$($c.Text)' bounds ($($c.Left),$($c.Top),$($c.Right),$($c.Bottom)) lie outside $($parent.GetType().Name) client (${cw}x${ch})"
            }
            if ($c.Controls.Count -gt 0) { Test-Bounds $c }
        }
    }
    Test-Bounds $form
    Write-Output "check ok: $($form.ClientSize.Width)x$($form.ClientSize.Height), $($form.Controls.Count) top panels, Play enabled: $($buttons.Play.Enabled), greyed: $(($script:blocked.Keys | Sort-Object) -join ', ')"
    $form.Dispose(); exit 0
}
# The first start has no game folder yet: ask for it at once.
$form.Add_Shown({
    if (-not $gameBox.Text.Trim()) {
        $d = New-Object System.Windows.Forms.FolderBrowserDialog
        $d.Description = 'Pick your own copy of the title: the folder that holds MicrosoftGame.config'
        if ($d.ShowDialog($form) -eq 'OK') { $gameBox.Text = $d.SelectedPath }
    }
})
[void]$form.ShowDialog()
