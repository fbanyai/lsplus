# Builds the release binaries and copies them to the tools folder.
# Cargo has no after-build event, so this script is the build command to use.
#   .\build.ps1                    # copy to D:\Tools\lsplus
#   .\build.ps1 -Dest C:\bin       # copy to a different folder
param([string]$Dest = 'D:\Tools\lsplus')

$ErrorActionPreference = 'Stop'

cargo build --release --workspace --manifest-path "$PSScriptRoot\Cargo.toml"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

New-Item -ItemType Directory -Force -Path $Dest | Out-Null
foreach ($exe in 'lsplus.exe', 'lsplus-gui.exe') {
    Copy-Item -Force "$PSScriptRoot\target\release\$exe" $Dest
    Write-Host "copied $exe -> $Dest"
}
