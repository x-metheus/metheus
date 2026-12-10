param([switch]$Release)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if (-not $IsWindows -or [Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64') { throw 'Build on Windows x64 with PowerShell 7.' }
$root = (Resolve-Path "$PSScriptRoot/../../..").Path
Push-Location $root
try {
  $lane = Join-Path $root '.lane/windows-app'
  New-Item -ItemType Directory -Force "$lane/cargo", "$lane/target", "$root/.lane/dist" | Out-Null
  $env:CARGO_HOME = "$lane/cargo"
  $env:CARGO_TARGET_DIR = "$lane/target"
  & bun install --cwd tools/release --frozen-lockfile
  if ($LASTEXITCODE) { throw 'Release tool dependency install failed' }
  & bun install --cwd apps/metheus --frozen-lockfile
  if ($LASTEXITCODE) { throw 'Desktop dependency install failed' }
  $mode = if ($Release) { '--windows-release' } else { '--windows-preview' }
  $overlay = & bun --no-env-file tools/release/build-config.ts $mode
  if ($LASTEXITCODE) { throw 'Tauri build config generation failed' }
  if ($Release) {
    if (-not (Select-String -Path apps/metheus/src-tauri/Cargo.toml -Pattern '^tauri-plugin-updater\s*=' -Quiet)) { throw 'The desktop app must include tauri-plugin-updater to build a release.' }
    $version = ($overlay | ConvertFrom-Json).version
  } else {
    $version = (Get-Content apps/metheus/src-tauri/tauri.conf.json -Raw | ConvertFrom-Json).version
  }
  $env:APP_VERSION = $version
  & bun tools/release/build-agent-daemon.ts
  if ($LASTEXITCODE) { throw 'Agent Daemon build failed' }
  $config = "$lane/build-config.json"
  $overlay | Set-Content $config -Encoding utf8
  Push-Location apps/metheus
  try {
    & bun ../../tools/release/release-rustflags.ts bun run tauri build --bundles nsis --config $config -- --locked
    if ($LASTEXITCODE) { throw 'Tauri NSIS build failed' }
  }
  finally { Pop-Location }
  $installers = @(Get-ChildItem "$env:CARGO_TARGET_DIR/release/bundle/nsis/*-setup.exe")
  if ($installers.Count -ne 1) { throw 'Expected exactly one NSIS installer.' }
  $signed = (Get-AuthenticodeSignature $installers[0].FullName).Status -eq 'Valid'
  if ($env:WINDOWS_CERTIFICATE_THUMBPRINT -and -not $signed) { throw 'Requested Authenticode signing did not produce a valid signature.' }
  $env:WINDOWS_AUTHENTICODE_SIGNED = $signed.ToString().ToLowerInvariant()
  $label = if ($signed) { 'signed' } else { 'unsigned-preview' }
  $artifact = "$root/.lane/dist/metheus_${version}_x64-${label}-setup.exe"
  Copy-Item $installers[0].FullName $artifact
  if ($Release) { Copy-Item "$($installers[0].FullName).sig" "$artifact.sig" }
  "$((Get-FileHash $artifact -Algorithm SHA256).Hash.ToLowerInvariant())  $([IO.Path]::GetFileName($artifact))" | Set-Content "$artifact.sha256" -Encoding utf8
  @{ artifact = $artifact; authenticodeSigned = $signed; label = $label; version = $version } | ConvertTo-Json | Set-Content "$lane/build-result.json"
  if ($env:GITHUB_ENV) { "WINDOWS_AUTHENTICODE_SIGNED=$env:WINDOWS_AUTHENTICODE_SIGNED" | Out-File $env:GITHUB_ENV -Append -Encoding utf8 }
} finally { Pop-Location }
