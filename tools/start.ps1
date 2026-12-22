# Sets up whatever is missing, then starts the console in a window.
# "Start Horizon Emu.cmd" runs this; it can be run any number of times.
#
#   -SetupOnly  stop before starting the console
#   -NoSave     forget what the console writes when it is closed
#   -DryRun     only say which build tools would be installed
param([switch]$SetupOnly, [switch]$NoSave, [switch]$DryRun)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $root
Add-Type -AssemblyName System.IO.Compression.FileSystem

function Say($text) { Write-Host "`n== $text" -ForegroundColor Cyan }
function Have($name) { [bool](Get-Command $name -CommandType Application -ErrorAction SilentlyContinue) }

# Programs installed a moment ago are only on the PATH of new consoles.
function Update-SearchPath {
    $places = @($env:Path) +
        [Environment]::GetEnvironmentVariable('Path', 'Machine') +
        [Environment]::GetEnvironmentVariable('Path', 'User') +
        "$env:USERPROFILE\.cargo\bin" + "$env:ProgramFiles\CMake\bin"
    if ($env:CARGO_HOME) { $places += "$env:CARGO_HOME\bin" }
    $env:Path = (($places -join ';') -split ';' | Where-Object { $_ } | Select-Object -Unique) -join ';'
}

function Find-Compiler {
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    if (-not (Test-Path -LiteralPath $vswhere)) { return $false }
    [bool](& $vswhere -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath)
}

function Install-Tool($name, $id, $override) {
    if ($DryRun) { Write-Host "would install $name ($id)"; return }
    if (-not (Have 'winget')) {
        throw "$name is missing, and so is winget to install it with. Install 'App Installer' from the Microsoft Store, then start this again."
    }
    Say "Installing $name (Windows may ask for permission)"
    $arguments = @('install', '--id', $id, '--exact', '--source', 'winget',
        '--accept-package-agreements', '--accept-source-agreements')
    if ($override) { $arguments += @('--override', $override) }
    & winget @arguments
    Update-SearchPath
}

function Install-Tools {
    Update-SearchPath
    if (-not (Find-Compiler)) {
        Install-Tool 'the Visual C++ build tools, several GB' 'Microsoft.VisualStudio.2022.BuildTools' `
            '--wait --passive --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended'
        if (-not $DryRun -and -not (Find-Compiler)) {
            throw 'The Visual C++ build tools did not install. If Windows asks for a restart, restart and start this again.'
        }
    }
    foreach ($tool in @(
            @('cmake', 'CMake', 'Kitware.CMake'),
            @('ninja', 'Ninja', 'Ninja-build.Ninja'),
            @('cargo', 'Rust', 'Rustlang.Rustup'))) {
        if (Have $tool[0]) { continue }
        Install-Tool $tool[1] $tool[2]
        if (-not $DryRun -and -not (Have $tool[0])) {
            throw "$($tool[1]) did not install, or needs a new console: close this window and start again."
        }
    }
    if (-not $DryRun -and (Have 'rustup')) {
        # A fresh rustup may come without a compiler.
        if (-not (& rustup toolchain list | Select-String -Quiet '-msvc')) {
            Say 'Installing the Rust compiler'
            & rustup default stable-x86_64-pc-windows-msvc
            if ($LASTEXITCODE) { throw 'The Rust compiler did not install.' }
        }
    }
}

# The first zip file here with an entry of that name.
function Find-Zip($pattern) {
    foreach ($file in Get-ChildItem -LiteralPath $root -Filter *.zip -File) {
        $zip = [IO.Compression.ZipFile]::OpenRead($file.FullName)
        try { if ($zip.Entries | Where-Object { $_.Name -like $pattern } | Select-Object -First 1) { return $file.FullName } }
        finally { $zip.Dispose() }
    }
}

function Expand-Firmware {
    if (Test-Path "$root\fw\*.nca") { return }
    $source = Find-Zip '*.nca'
    if (-not $source) {
        throw "No firmware found. Put a zip of your console's firmware (*.nca files) in`n  $root`nand start this again."
    }
    Say "Unpacking the firmware from $(Split-Path -Leaf $source)"
    if (Test-Path "$root\fw") { throw "$root\fw is there but holds no firmware: move it away and start this again." }
    # Under another name until it is whole.
    $partial = "$root\fw.partial"
    if (Test-Path $partial) { Remove-Item -LiteralPath $partial -Recurse }
    [void](New-Item -ItemType Directory $partial)
    $zip = [IO.Compression.ZipFile]::OpenRead($source)
    try {
        foreach ($entry in $zip.Entries) {
            if ($entry.Name -like '*.nca') {
                [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $partial $entry.Name))
            }
        }
    } finally { $zip.Dispose() }
    Move-Item -LiteralPath $partial "$root\fw"
}

function Read-ProdKeys {
    foreach ($file in "$root\prod.keys", "$root\keys\prod.keys") {
        if (Test-Path -LiteralPath $file) { return [IO.File]::ReadAllText($file) }
    }
    $source = Find-Zip 'prod.keys'
    if (-not $source) {
        throw "No keys found. Put your console's prod.keys, or a zip with it, in`n  $root`nand start this again."
    }
    $zip = [IO.Compression.ZipFile]::OpenRead($source)
    try {
        $entry = $zip.Entries | Where-Object { $_.Name -eq 'prod.keys' } | Select-Object -First 1
        $reader = New-Object IO.StreamReader($entry.Open())
        try { return $reader.ReadToEnd() } finally { $reader.Dispose() }
    } finally { $zip.Dispose() }
}

# The emulated console is one of its own: it has the keys all consoles share,
# and a device key made up here, which its storage is encrypted with.
function New-ConsoleKeys {
    $keys = "$root\keys\virtual.keys"
    if (Test-Path -LiteralPath $keys) { return }
    if (Test-Path -LiteralPath "$root\keys\console\emmc.img") {
        throw "keys\virtual.keys is missing, and the console's storage (keys\console\emmc.img) can only be read with it. Put it back, or move the storage away for a new console."
    }
    Say "Making the console's keys"
    $own = '^\s*(device_key\w*|bis_key_\d\d|eticket_rsa_keypair|ssl_rsa_key|sd_seed|save_mac_key|secure_boot_key|tsec_key)\s*='
    $lines = @((Read-ProdKeys) -split "`r?`n" | Where-Object { $_ -and $_ -notmatch $own })
    $random = New-Object byte[] 16
    $generator = [Security.Cryptography.RandomNumberGenerator]::Create()
    $generator.GetBytes($random)
    $generator.Dispose()
    $lines += 'device_key = ' + (($random | ForEach-Object { $_.ToString('x2') }) -join '')
    [void](New-Item -ItemType Directory -Force "$root\keys")
    [IO.File]::WriteAllText($keys, ($lines -join "`n") + "`n")
}

# Runs the emulator to make a file, which has its name only once it is whole.
function New-File($file, $what, $command) {
    if (Test-Path -LiteralPath $file) { return }
    Say $what
    [void](New-Item -ItemType Directory -Force (Split-Path -Parent $file))
    $partial = "$file.partial"
    if (Test-Path -LiteralPath $partial) { Remove-Item -LiteralPath $partial }
    & $emulator $command $partial --keys "$root\keys\virtual.keys" --firmware "$root\fw"
    if ($LASTEXITCODE -or -not (Test-Path -LiteralPath $partial)) {
        throw "$what failed. The keys may be too old for this firmware."
    }
    Move-Item -LiteralPath $partial $file
}

$emulator = "$root\target\release\horizon-emu.exe"
$storage = "$root\keys\console\emmc.img"
try {
    Install-Tools
    if ($DryRun) { exit 0 }

    # Two consoles must not write to one storage, and Windows does not let a
    # running program be rebuilt.
    if (Get-Process horizon-emu -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $emulator }) {
        throw 'Horizon Emu is running already: close its window first.'
    }
    # What only the user can supply is asked for before the long build.
    Expand-Firmware
    New-ConsoleKeys

    Say 'Building the emulator (some minutes the first time)'
    & cargo build --release --locked --bin horizon-emu
    if ($LASTEXITCODE) { throw 'The build failed; the reason is above. If it asks for a newer Rust, run: rustup update stable' }

    New-File "$root\fw\kernel.elf" 'Taking the kernel out of the firmware' 'extract-kernel'
    New-File $storage "Installing the firmware on the console's storage" 'format-emmc'
    if ($SetupOnly) { Say 'All set up'; exit 0 }

    Say 'Starting. The first picture takes about a minute.'
    Write-Host @'
Keys:  A  Space or Enter     B  B or Backspace     X  X     Y  Y
       directions  arrows    left stick  W A S D   right stick  I J K L
       L  U   ZL  Q   R  R or O   ZR  E   +  =   -  -   HOME  H   POWER  P
       The mouse touches the screen. A gamepad works too.
'@
    $console = @('boot', "$root\fw\kernel.elf", '--keys', "$root\keys\virtual.keys",
        '--emmc', $storage, '--joycons', '0', '--window')
    if (-not $NoSave) { $console += '--emmc-writable' }
    & $emulator @console
    exit $LASTEXITCODE
} catch {
    Write-Host "`n$($_.Exception.Message)" -ForegroundColor Red
    exit 1
}
