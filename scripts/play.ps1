# Starts the title with the settings this fork is played with (README.md, "How to run it").
# It runs as the Series S, at 1280x720.
#   scripts\play.ps1 -Exe <path of your own copy's executable>
# -Safe         without the newer, faster ways (the first thing to try when something is wrong)
# -RayTracing   the title's own ray-traced indirect light: lit interiors, about a third slower
# -Build        target\diag (the default, the build all measurements are of) or target\release
# -More         other settings: -More @{TIDEWALK_PANEL='1'}
# Device-removed data keeps page faults only (TIDEWALK_D3D12_DRED=faults): the runtime's breadcrumbs
# after every command (=light) cost an RTX 2080 Ti about 37 ms of card time a frame. For a device
# loss: -More @{TIDEWALK_D3D12_DRED='light'}
# Run it from a normal window, not as administrator: the driver then keeps its shader cache elsewhere.
# These are the settings the first measurements were made with. scripts\play-nvidia.ps1 and tidewalk.exe play set
# more since (the heaps' records at the submit, write-combined copies left on the card, the texture pool's): to
# compare with those, pass them with -More.
param(
    [Parameter(Mandatory)][string]$Exe,
    [switch]$Safe,
    [switch]$RayTracing,
    [ValidateSet('diag', 'release')][string]$Build = 'diag',
    [hashtable]$More = @{}
)
$settings = @{
    TIDEWALK_TEXTURE_NO_WAIT = '1'; TIDEWALK_RELAY = '2'; TIDEWALK_WIDE_BACK = '1'; TIDEWALK_CARD_REHASH_RUNS = '1'
    TIDEWALK_JOIN_COPIES = '1'; TIDEWALK_INDIRECT_WINDOW = '1'; TIDEWALK_RELAY_COPY = '1'; TIDEWALK_CARD_STEPS = '2'
    TIDEWALK_INDIRECT_BATCH = '2'; TIDEWALK_MAP_THREADS = '1'; TIDEWALK_TITLE_PRIORITIES = '0'; TIDEWALK_CARD_AWAKE = '0'
    TIDEWALK_SHOW_AFTER = '1'; TIDEWALK_AMBIENT = '0.8'; TIDEWALK_D3D12_DRED = 'faults'; TIDEWALK_SKIP_PIPELINES = 'none'
    TIDEWALK_DISPLAY_MODE = '1280x720'
}
if ($Safe) {
    $settings.TIDEWALK_UNDER_WIDE = '0'; $settings.TIDEWALK_LAND_ECHO = '0'
} else {
    $settings.TIDEWALK_THIN = '1'; $settings.TIDEWALK_JOIN_PARTS = '8'; $settings.TIDEWALK_UPLOAD_AHEAD = '1'
}
if ($RayTracing) { $settings.TIDEWALK_BVH_BUILDER = '1' }
foreach ($k in $More.Keys) { $settings[$k] = $More[$k] }

$tidewalk = Join-Path $PSScriptRoot "..\target\$Build\tidewalk.exe"
if (-not (Test-Path $tidewalk)) { Write-Host "No $tidewalk. Build it first (README.md)."; exit 1 }
if (-not (Test-Path $Exe)) { Write-Host "No $Exe."; exit 1 }
# (Other settings left over in this window go; where your files are, and which card, stay: the launcher's KEPT,
# apps\tidewalk\src\play.rs. Without TIDEWALK_HOME here the files went to %LOCALAPPDATA%, #751.)
$paths = 'TIDEWALK_MENU_PAD', 'TIDEWALK_HOME', 'TIDEWALK_ADAPTER', 'TIDEWALK_CONFIG', 'TIDEWALK_GAME_DIR', 'TIDEWALK_CACHE_DIR', 'TIDEWALK_DATA_DIR', 'TIDEWALK_STREAMLINE_DIR', 'TIDEWALK_FIDELITYFX_DIR', 'TIDEWALK_LOG'
Get-ChildItem Env:TIDEWALK_* | Where-Object { $_.Name -notin $paths } | ForEach-Object { Remove-Item "Env:$($_.Name)" }
foreach ($k in $settings.Keys) { Set-Item "Env:$k" $settings[$k] }
$Exe = (Resolve-Path $Exe).Path
Push-Location (Join-Path $PSScriptRoot '..')   # tidewalk.toml is looked for here
try { & $tidewalk run $Exe --console series-s --execute } finally { Pop-Location }
exit $LASTEXITCODE
