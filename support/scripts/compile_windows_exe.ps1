# Run from a Windows developer shell with FVM and Inno Setup on PATH.
# The optional helper is built and signed separately for Windows sharing.
param(
    [string]$SignTool,
    [switch]$IncludeSignedMsix
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot\..\..").Path
$payload = Join-Path ([System.IO.Path]::GetTempPath()) ("remotesend-" + [guid]::NewGuid())
$output = Join-Path $root 'app\dist\windows'
$helper = Join-Path $root 'app\windows\remotesend_msix_helper.msix'
$flags = @("/DPayloadDir=$payload", "/DResultDir=$output")
if ($SignTool) {
    $flags += "/SMySignTool=$SignTool"
} else {
    $flags += '/DSkipSignTool'
}
if ($IncludeSignedMsix) {
    if (!(Test-Path $helper) -or (Get-AuthenticodeSignature $helper).Status -ne 'Valid') {
        throw 'Build and sign the RemoteSend MSIX helper first.'
    }
} else {
    $flags += '/DSkipMsixHelper'
}
New-Item -ItemType Directory -Path $payload | Out-Null
Push-Location "$root\app"
try {
    & fvm flutter pub get
    if ($LASTEXITCODE) { throw 'Dependency installation failed.' }
    & fvm flutter build windows --release
    if ($LASTEXITCODE) { throw 'Windows build failed.' }
    New-Item -ItemType Directory -Force -Path $output | Out-Null
    Copy-Item 'build\windows\x64\runner\Release\*' -Destination $payload -Recurse
    Copy-Item 'assets\packaging\logo.ico' -Destination $payload
    Copy-Item "$root\support\build\windows\x64\*" -Destination $payload -Recurse
    & iscc @flags "$PSScriptRoot\compile_windows_exe-inno.iss"
    if ($LASTEXITCODE) { throw 'Inno Setup failed.' }
    Get-FileHash (Join-Path $output 'remotesend.exe') -Algorithm SHA256
} finally {
    Pop-Location
    Remove-Item -LiteralPath $payload -Recurse -Force
}
