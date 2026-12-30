#Requires -PSEdition Desktop
param(
    [ValidateSet('Debug', 'Release', 'Check', 'Test')]
    [string]$Mode = 'Release',
    [ValidateSet('x64', 'arm64')]
    [string]$Arch = 'x64'
)

$ErrorActionPreference = 'Stop'

$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { 'D:\AI\Tools\Rust\cargo' }
$rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { 'D:\AI\Tools\Rust\rustup' }
$mingwHome = if ($env:LLVM_MINGW_HOME) { $env:LLVM_MINGW_HOME } else {
    Get-ChildItem 'D:\AI\Tools\LLVM-MinGW' -Directory -ErrorAction SilentlyContinue |
        Select-Object -First 1 -ExpandProperty FullName
}

if (-not (Test-Path (Join-Path $cargoHome 'bin\cargo.exe'))) {
    throw "cargo.exe not found under $cargoHome"
}
if (-not $mingwHome) {
    throw 'LLVM-MinGW not found'
}

# FFmpeg must match the architecture of the PC that runs the app.
if ($Arch -eq 'arm64') {
    $target = 'aarch64-pc-windows-gnullvm'
    $toolPrefix = 'aarch64-w64-mingw32'
    $ffmpegShared = if ($env:FFMPEG_ARM64_SHARED_HOME) { $env:FFMPEG_ARM64_SHARED_HOME } else { 'D:\AI\Tools\ffmpeg-arm64-shared' }
    $env:CARGO_TARGET_AARCH64_PC_WINDOWS_GNULLVM_LINKER = Join-Path $mingwHome "bin\$toolPrefix-clang.exe"
} else {
    $target = 'x86_64-pc-windows-gnu'
    $toolPrefix = 'x86_64-w64-mingw32'
    $ffmpegShared = if ($env:FFMPEG_SHARED_HOME) { $env:FFMPEG_SHARED_HOME } else { 'D:\AI\Tools\ffmpeg-shared' }
}

$ffmpegHome = Join-Path $ffmpegShared 'bin'
if (-not (Test-Path (Join-Path $ffmpegShared 'include\libavformat\avformat.h'))) {
    throw "Shared FFmpeg for $Arch not found in $ffmpegShared"
}

$env:CARGO_HOME = $cargoHome
$env:RUSTUP_HOME = $rustupHome
$env:FFMPEG_SHARED_DIR = $ffmpegShared
$env:FFMPEG_HOME = $ffmpegHome
$env:PATH = "$(Join-Path $cargoHome 'bin');$ffmpegHome;$env:PATH"
$env:WINDRES = Join-Path $mingwHome "bin\$toolPrefix-windres.exe"
$env:CC = Join-Path $mingwHome "bin\$toolPrefix-clang.exe"
$env:AR = Join-Path $mingwHome "bin\$toolPrefix-ar.exe"

$manifest = Join-Path $PSScriptRoot 'Cargo.toml'
$cargoArgs = @(switch ($Mode) {
    'Debug'   { 'build' }
    'Release' { 'build', '--release' }
    'Check'   { 'check' }
    'Test'    { 'test' }
}) + @('--manifest-path', $manifest, '--target', $target)

& cargo @cargoArgs
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

if ($Mode -eq 'Debug' -or $Mode -eq 'Release') {
    $profileDir = if ($Mode -eq 'Release') { 'release' } else { 'debug' }
    $srcExe = Join-Path $PSScriptRoot "target\$target\$profileDir\goose-clipper.exe"
    $outDir = Join-Path $PSScriptRoot "build\$Arch"
    $outExe = Join-Path $outDir 'GooseClipper.exe'

    New-Item -ItemType Directory -Path $outDir -Force | Out-Null
    $running = @(Get-Process -Name 'GooseClipper' -ErrorAction SilentlyContinue | Where-Object Path -eq $outExe)
    if ($running.Count -gt 0) {
        $running | Stop-Process -Force
        foreach ($p in $running) {
            try { [void]$p.WaitForExit(3000) } catch {}
        }
    }
    Copy-Item -LiteralPath $srcExe -Destination $outExe -Force

    $runtimeFiles = @('ffmpeg.exe', 'ffprobe.exe') + @(
        Get-ChildItem -LiteralPath $ffmpegHome -Filter '*.dll' | Select-Object -ExpandProperty Name
    )
    foreach ($tool in $runtimeFiles) {
        $src = Get-Item (Join-Path $ffmpegHome $tool) -ErrorAction SilentlyContinue
        if (-not $src) {
            throw "$tool for $Arch not found in $ffmpegHome"
        }
        $dst = Get-Item (Join-Path $outDir $tool) -ErrorAction SilentlyContinue
        if (-not $dst -or $dst.Length -ne $src.Length -or $dst.LastWriteTime -ne $src.LastWriteTime) {
            Copy-Item -LiteralPath $src.FullName -Destination $outDir -Force
        }
    }
    Write-Output "Built: $outExe"
}

exit 0
