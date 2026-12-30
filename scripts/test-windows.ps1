# Installs version 1.11 and then this version over it, as the updater does, and
# starts it: first the setup wizard, then the main window. Saves screenshots.
# Only for throwaway computers: it installs and removes OpenDS5.
param([Parameter(Mandatory)] [string] $Setup)
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
$Folder = Join-Path $env:LOCALAPPDATA "OpenDS5"
$App = Join-Path $Folder "opends5.exe"
$Settings = Join-Path $env:APPDATA "OpenDS5"

function Install([string] $File, [string[]] $Options) {
  $Process = Start-Process $File $Options -PassThru
  if (!$Process.WaitForExit(240000)) { throw "$File did not finish" }
  if ($Process.ExitCode) { throw "$File ended with $($Process.ExitCode)" }
}

function Test-Window([string] $Title, [string] $Picture) {
  $Process = Start-Process $App -PassThru
  $Deadline = (Get-Date).AddSeconds(90)
  do {
    Start-Sleep 2
    $Process.Refresh()
    if ($Process.HasExited) { throw "the app quit with $($Process.ExitCode)" }
  } until ($Process.MainWindowTitle -eq $Title -or (Get-Date) -gt $Deadline)
  $Found = $Process.MainWindowTitle
  Start-Sleep 12
  $Area = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
  $Image = New-Object System.Drawing.Bitmap $Area.Width, $Area.Height
  [System.Drawing.Graphics]::FromImage($Image).CopyFromScreen($Area.Location, [System.Drawing.Point]::Empty, $Area.Size)
  $Image.Save((Join-Path $PWD $Picture))
  $Process.Refresh()
  if ($Process.HasExited) { throw "the app quit with $($Process.ExitCode)" }
  if ($Found -ne $Title) { throw "its window is '$Found', not '$Title'" }
  # The page runs in WebView2's processes, which belong to the app.
  $Pages = @(Get-CimInstance Win32_Process -Filter "Name = 'msedgewebview2.exe' AND ParentProcessId = $($Process.Id)")
  if (!$Pages) { throw "WebView2 does not run" }
  taskkill /T /F /PID $Process.Id | Out-Null
  Start-Sleep 3
  "ok: window '$Title'"
}

$Old = Join-Path $env:RUNNER_TEMP "opends5-1.11.exe"
Invoke-WebRequest "https://github.com/Virmin8/OpenDS5/releases/download/v1.11.0/OpenDS5-Companion-Setup-1.11.0.exe" -OutFile $Old
Install $Old "/S"
$OldApp = Get-ChildItem "$env:LOCALAPPDATA\Programs" -Recurse -Filter "OpenDS5*.exe" | Select-Object -First 1
if (!$OldApp) { throw "1.11 was not installed" }
New-Item -ItemType Directory -Force $Settings | Out-Null
Set-Content (Join-Path $Settings "kept.txt") "settings"

Install (Resolve-Path $Setup) "/S"
if (!(Test-Path $App)) { throw "$App is missing" }
if (Test-Path $OldApp.FullName) { throw "1.11 is still there: $($OldApp.FullName)" }
if (!(Test-Path (Join-Path $Settings "kept.txt"))) { throw "the settings are gone" }
"ok: upgrade from 1.11"

Test-Window "OpenDS5 Setup" "windows-setup.png"
Set-Content (Join-Path $Settings "settings.json") '{"setupSkipped":true}'
Test-Window "OpenDS5" "windows-main.png"
