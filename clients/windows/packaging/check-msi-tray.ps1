<#
.SYNOPSIS
  Prove the Windows tray app from a clean x64 MSI install.

.DESCRIPTION
  Run on an interactive Windows 10 22H2 or Windows 11 x64 desktop. Installs the
  MSI, launches the Start menu shortcut, checks the first-run explanation and
  the no-key/no-network Demo, opens typed Ask, Status, Stop and Retry, checks
  one instance per user and that Quit stops the brain the app started. Then
  starts a separate brain, checks the app uses it without owning it, keeps the
  existing CLI working, and uninstalls. Leaves the MSI logs in -LogDir.
#>
param(
  [Parameter(Mandatory = $true)] [string] $Msi,
  [string] $LogDir = (Join-Path $env:TEMP "freefall-msi-tray")
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

if (-not (Test-Path -LiteralPath $Msi)) { throw "MSI not found: $Msi" }
$Msi = (Resolve-Path -LiteralPath $Msi).Path
New-Item -ItemType Directory -Force -Path $LogDir | Out-Null

Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public static class FreefallTrayNative {
  [DllImport("user32.dll", CharSet=CharSet.Unicode)]
  public static extern IntPtr FindWindow(string cls, string title);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)]
  public static extern IntPtr FindWindowExW(IntPtr parent, IntPtr after, string cls, string title);
  [DllImport("user32.dll")]
  public static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr wparam, IntPtr lparam);
  [DllImport("user32.dll", EntryPoint="SendMessageW")]
  public static extern IntPtr SendMessagePlain(IntPtr hwnd, uint msg, IntPtr wparam, IntPtr lparam);
  [DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageW")]
  public static extern IntPtr SendMessageText(IntPtr hwnd, uint msg, IntPtr wparam, StringBuilder lparam);
  [DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageW")]
  public static extern IntPtr SendMessageStr(IntPtr hwnd, uint msg, IntPtr wparam, string lparam);
  [DllImport("user32.dll", EntryPoint="GetWindowLongW")]
  public static extern int GetWindowLong(IntPtr hwnd, int index);
  // WM_GETTEXT works across processes (GetWindowText does not for controls).
  public static string Text(IntPtr hwnd) {
    int n = (int)SendMessagePlain(hwnd, 0x000E, IntPtr.Zero, IntPtr.Zero);
    if (n <= 0) return "";
    var sb = new StringBuilder(n + 1);
    SendMessageText(hwnd, 0x000D, (IntPtr)(n + 1), sb);
    return sb.ToString();
  }
  // The read-only output (longest) or the editable input Edit of a window.
  public static IntPtr EditControl(IntPtr parent, bool readOnly) {
    IntPtr best = IntPtr.Zero;
    IntPtr h = IntPtr.Zero;
    int bestLen = -1;
    while ((h = FindWindowExW(parent, h, "Edit", null)) != IntPtr.Zero) {
      bool ro = (GetWindowLong(h, -16) & 0x0800) != 0;
      if (ro != readOnly) continue;
      if (!readOnly) return h;
      int n = Text(h).Length;
      if (n > bestLen) { bestLen = n; best = h; }
    }
    return best;
  }
  public static IntPtr Button(IntPtr parent, string text) {
    IntPtr h = IntPtr.Zero;
    while ((h = FindWindowExW(parent, h, "Button", null)) != IntPtr.Zero) {
      if (Text(h) == text) return h;
    }
    return IntPtr.Zero;
  }
}
"@

$Install = Join-Path $env:ProgramFiles "Freefall"
$TrayExe = Join-Path $Install "bin\freefall-tray.exe"
$CliExe = Join-Path $Install "bin\freefall-windows.exe"
$Python = Join-Path $Install "brain\python\python.exe"
$BrainCmd = Join-Path $Install "freefall-brain.cmd"
$Shortcut = Join-Path $env:ProgramData "Microsoft\Windows\Start Menu\Programs\Freefall.lnk"
$LocalApp = Join-Path $env:LOCALAPPDATA "Freefall"
$Settings = Join-Path $LocalApp "settings.ini"

$Installed = $false
$AppPid = $null
$BrainPid = $null
$External = $null
$OldKeys = @{}
$EnvNames = @("OPENAI_API_KEY", "ANTHROPIC_API_KEY", "GEMINI_API_KEY", "OPENROUTER_API_KEY",
              "FREEFALL_FAKE_CHUNK_MS", "FREEFALL_DATA_DIR")

function Restore-Env {
  foreach ($k in $EnvNames) {
    if ($OldKeys.ContainsKey($k) -and $null -ne $OldKeys[$k]) {
      Set-Item -Path "Env:$k" -Value $OldKeys[$k]
    } else {
      Remove-Item -Path "Env:$k" -ErrorAction SilentlyContinue
    }
  }
}

$Zero = [IntPtr]::Zero

function Find-Window([string] $Name) {
  $h = [FreefallTrayNative]::FindWindow("FreefallWindow", $Name)
  if ($h -eq $Zero) { return $null }
  return $h
}

function Wait-Until([scriptblock] $Test, [string] $What, [int] $Seconds = 30) {
  $deadline = (Get-Date).AddSeconds($Seconds)
  while ((Get-Date) -lt $deadline) {
    try {
      $got = & $Test
      if ($got) { return $got }
    } catch { }
    Start-Sleep -Milliseconds 200
  }
  throw "timed out waiting for $What"
}

function Wait-Window([string] $Name, [int] $Seconds = 30) {
  return Wait-Until { Find-Window $Name } "window '$Name'" $Seconds
}

function Wait-No-Window([string] $Name, [int] $Seconds = 20) {
  Wait-Until { if (-not (Find-Window $Name)) { $true } else { $false } } "window '$Name' to close" $Seconds | Out-Null
}

function Invoke-Button($Window, [string] $Name) {
  $button = [FreefallTrayNative]::Button($Window, $Name)
  if ($button -eq $Zero) { throw "button '$Name' not found" }
  # BM_CLICK: the same BN_CLICKED the user's click sends.
  if (-not [FreefallTrayNative]::PostMessage($button, 0x00F5, $Zero, $Zero)) {
    throw "could not click '$Name'"
  }
}

function Get-DialogText($Window) {
  $edit = [FreefallTrayNative]::EditControl($Window, $true)
  if ($edit -eq $Zero) { return "" }
  return [FreefallTrayNative]::Text($edit)
}

function Set-AskText($Window, [string] $Text) {
  $edit = [FreefallTrayNative]::EditControl($Window, $false)
  if ($edit -eq $Zero) { throw "editable Ask field not found" }
  [FreefallTrayNative]::SendMessageStr($edit, 0x000C, $Zero, $Text) | Out-Null
}

function Get-TextWhen($Window, [string] $Needle, [int] $Seconds = 30) {
  $deadline = (Get-Date).AddSeconds($Seconds)
  $last = ""
  while ((Get-Date) -lt $deadline) {
    try {
      $last = Get-DialogText $Window
      if ($last -like "*$Needle*") { return $last }
    } catch { }
    Start-Sleep -Milliseconds 200
  }
  throw "text '$Needle' did not appear; last text was:`n$last"
}

function Post-TrayCommand([int] $Id) {
  $tray = Wait-Until {
    $h = [FreefallTrayNative]::FindWindow("FreefallWindow", "Freefall")
    if ($h -ne [IntPtr]::Zero) { $h } else { $null }
  } "the tray window"
  # WM_COMMAND, button-like code 0, the menu id in wParam.
  if (-not [FreefallTrayNative]::PostMessage($tray, 0x0111, [IntPtr]$Id, [IntPtr]::Zero)) {
    throw "could not post tray command $Id"
  }
}

function Test-Port([int] $Port) {
  $client = New-Object System.Net.Sockets.TcpClient
  try {
    $ar = $client.BeginConnect("127.0.0.1", $Port, $null, $null)
    if (-not $ar.AsyncWaitHandle.WaitOne(250, $false)) { return $false }
    $client.EndConnect($ar)
    return $true
  } catch {
    return $false
  } finally {
    $client.Close()
  }
}

function Wait-Port([int] $Port, [int] $Seconds = 30) {
  Wait-Until { Test-Port $Port } "port $Port" $Seconds | Out-Null
}

function Wait-ProcessExit([int] $Id, [int] $Seconds = 20) {
  $deadline = (Get-Date).AddSeconds($Seconds)
  while ((Get-Date) -lt $deadline) {
    if (-not (Get-Process -Id $Id -ErrorAction SilentlyContinue)) { return }
    Start-Sleep -Milliseconds 100
  }
  throw "process $Id did not exit"
}

function Get-BrainChildren([int] $ParentPid) {
  return @(Get-CimInstance Win32_Process -Filter "Name='python.exe'" |
    Where-Object {
      $_.ParentProcessId -eq $ParentPid -and
      $_.CommandLine -like "*freefall.cli serve*"
    })
}

function Assert-LoopbackOnly([int] $ProcessId, [string] $What) {
  $conns = @(Get-NetTCPConnection -OwningProcess $ProcessId -ErrorAction SilentlyContinue)
  foreach ($c in $conns) {
    $remote = [string]$c.RemoteAddress
    if ($remote -and $remote -notin @("0.0.0.0", "::", "127.0.0.1", "::1")) {
      throw "$What opened a non-loopback connection to $remote"
    }
  }
}

try {
  if (Test-Path -LiteralPath $Install) { throw "not a clean install: $Install already exists" }
  if (Test-Path -LiteralPath $Shortcut) { throw "not a clean install: $Shortcut already exists" }
  if (Test-Path -LiteralPath $LocalApp) { Remove-Item -LiteralPath $LocalApp -Recurse -Force }
  foreach ($k in $EnvNames) {
    $OldKeys[$k] = [Environment]::GetEnvironmentVariable($k)
  }

  Write-Host "1/8 clean x64 MSI install"
  $installLog = Join-Path $LogDir "install.log"
  $p = Start-Process msiexec.exe -Wait -PassThru -ArgumentList "/i `"$Msi`" /qn /norestart /l*v `"$installLog`""
  if ($p.ExitCode -ne 0) { throw "msiexec /i failed with $($p.ExitCode); see $installLog" }
  $Installed = $true
  foreach ($path in @($TrayExe, $CliExe, $Python, $BrainCmd, $Shortcut)) {
    if (-not (Test-Path -LiteralPath $path)) { throw "install is missing $path" }
  }
  $shell = New-Object -ComObject WScript.Shell
  $lnk = $shell.CreateShortcut($Shortcut)
  if ([IO.Path]::GetFullPath($lnk.TargetPath) -ne [IO.Path]::GetFullPath($TrayExe)) {
    throw "Start menu shortcut targets '$($lnk.TargetPath)', expected '$TrayExe'"
  }
  if (([string]$lnk.Arguments).Trim() -ne "") {
    throw "Start menu shortcut has unexpected arguments: $($lnk.Arguments)"
  }

  # A dummy key proves Demo does not use it; a delay makes Stop/Retry testable.
  $env:OPENAI_API_KEY = "sk-freefall-msi-test-not-a-real-key"
  $env:FREEFALL_FAKE_CHUNK_MS = "70"

  Write-Host "2/8 Start menu launches the tray app and first run explains sharing"
  Start-Process -FilePath $Shortcut | Out-Null
  $onboard = Wait-Window "Welcome to Freefall" 40
  $explain = Get-TextWhen $onboard "Try Demo"
  foreach ($needle in @("What Freefall shares", "Nothing is captured or sent", "no key, no network",
                        "dry-runs one request", "clicks or types nothing", "Quit stops the brain")) {
    if ($explain -notlike "*$needle*") { throw "first-run explanation is missing: $needle" }
  }

  Write-Host "3/8 Demo needs no key or network and posts no input"
  Invoke-Button $onboard "Try Demo"
  Wait-No-Window "Welcome to Freefall"
  $app = Wait-Until { @(Get-Process -Name "freefall-tray" -ErrorAction SilentlyContinue) | Select-Object -First 1 } "the tray process"
  $AppPid = $app.Id
  $brain = Wait-Until {
    $children = @(Get-BrainChildren $AppPid)
    foreach ($c in $children) {
      if ($c.CommandLine -like "*--provider fake:demo*" -and $c.CommandLine -like "*--decider fake*" -and
          $c.CommandLine -like "*--stt fake:*" -and $c.CommandLine -like "*--host 127.0.0.1*") { $c }
    }
  } "the app's Demo brain child" 40
  $BrainPid = [int]$brain.ProcessId
  Assert-LoopbackOnly $AppPid "the tray app"
  Assert-LoopbackOnly $BrainPid "the Demo brain"

  Write-Host "4/8 one instance per user; typed Ask and Status"
  $second = Start-Process -FilePath $TrayExe -PassThru -Wait
  if ($second.ExitCode -ne 0) { throw "the second launch failed with $($second.ExitCode)" }
  if (@(Get-Process -Name "freefall-tray" -ErrorAction SilentlyContinue).Count -ne 1) {
    throw "a second freefall-tray process is running"
  }
  $ask = Wait-Window "Ask Freefall"
  $demoText = Get-TextWhen $ask "This is a dry run" 40
  if ($demoText -notlike "*Mode: Demo (no key, no network; dry run)*") { throw "Demo mode is not shown: $demoText" }
  if ($demoText -notlike "*Brain: started by Freefall*") { throw "Demo brain is not owned: $demoText" }
  if ($demoText -notlike "*Status: Done*") { throw "Demo did not finish: $demoText" }

  Post-TrayCommand 1002
  $statusWin = Wait-Window "Freefall status"
  $statusText = Get-TextWhen $statusWin "Mode: Demo (no key, no network; dry run)"
  if ($statusText -notlike "*Brain: started by Freefall*") { throw "Status lost the brain owner: $statusText" }
  Invoke-Button $statusWin "Close"
  Wait-No-Window "Freefall status"

  Write-Host "5/8 typed Ask, Stop, Retry"
  Set-AskText $ask "show me a dry run"
  Invoke-Button $ask "Ask"
  Start-Sleep -Milliseconds 700
  Post-TrayCommand 1004
  $stopped = Get-TextWhen $ask "Status: Stopped" 20
  if ($stopped -notlike "*Last request: show me a dry run*") { throw "Stop lost the request: $stopped" }
  if (-not (Get-Process -Id $BrainPid -ErrorAction SilentlyContinue)) { throw "Stop killed the brain child" }

  Post-TrayCommand 1003
  $retried = Get-TextWhen $ask "Status: Done" 40
  if ($retried -notlike "*Last request: show me a dry run*") { throw "Retry did not resend: $retried" }

  Write-Host "6/8 Quit stops only the child brain"
  Post-TrayCommand 1005
  Wait-ProcessExit $AppPid 20
  $deadline = (Get-Date).AddSeconds(10)
  while ((Get-Process -Id $BrainPid -ErrorAction SilentlyContinue) -and (Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 100
  }
  if (Get-Process -Id $BrainPid -ErrorAction SilentlyContinue) { throw "Quit left the brain child running" }
  if (@(Get-Process -Name "freefall-tray" -ErrorAction SilentlyContinue).Count -ne 0) {
    throw "Quit left the tray app running"
  }

  Write-Host "7/8 a separately started brain is used but never owned; the CLI still works"
  if (Test-Port 8765) { throw "port 8765 is already in use before the external brain starts" }
  $env:FREEFALL_FAKE_CHUNK_MS = "0"
  $env:FREEFALL_DATA_DIR = (Join-Path $LogDir "external-brain")
  $brainArgs = @("-B", "-m", "freefall.cli", "serve", "--host", "127.0.0.1", "--port", "8765",
                 "--provider", "fake:demo", "--decider", "fake", "--stt", "fake:")
  $External = Start-Process -FilePath $Python -ArgumentList $brainArgs -WorkingDirectory $Install -PassThru -WindowStyle Hidden
  Wait-Port 8765 30
  if ($External.HasExited) { throw "the external brain exited with $($External.ExitCode)" }
  New-Item -ItemType Directory -Force -Path $LocalApp | Out-Null
  Set-Content -LiteralPath $Settings -Value @("onboarded=1", "demo=0") -Encoding ASCII

  Start-Process -FilePath $Shortcut | Out-Null
  $app2 = Wait-Until { @(Get-Process -Name "freefall-tray" -ErrorAction SilentlyContinue) | Select-Object -First 1 } "the tray app using the external brain" 30
  $AppPid = $app2.Id
  $second2 = Start-Process -FilePath $TrayExe -PassThru -Wait
  if ($second2.ExitCode -ne 0) { throw "the second launch failed with $($second2.ExitCode)" }
  $ask2 = Wait-Window "Ask Freefall"
  $externalText = Get-TextWhen $ask2 "already running (not managed by Freefall)" 40
  if ($externalText -notlike "*Status: Ready*") { throw "the app did not become ready: $externalText" }
  if (@(Get-BrainChildren $AppPid).Count -ne 0) { throw "the app started a second brain beside the external one" }

  $cliOut = & $CliExe --fake --text "scroll down" 2>&1 | Out-String
  if ($LASTEXITCODE -ne 0) { throw "the installed CLI failed with $($LASTEXITCODE): $cliOut" }
  if ($cliOut -notlike "*session*" -or $cliOut -notlike "*ok=true*") { throw "CLI output is unexpected: $cliOut" }

  Post-TrayCommand 1005
  Wait-ProcessExit $AppPid 20
  if (-not (Get-Process -Id $External.Id -ErrorAction SilentlyContinue)) {
    throw "Quit stopped the separately started brain"
  }
  Stop-Process -Id $External.Id -Force
  Wait-ProcessExit $External.Id 10
  $External = $null

  Write-Host "8/8 clean uninstall"
  $uninstallLog = Join-Path $LogDir "uninstall.log"
  $u = Start-Process msiexec.exe -Wait -PassThru -ArgumentList "/x `"$Msi`" /qn /norestart /l*v `"$uninstallLog`""
  if ($u.ExitCode -ne 0) { throw "msiexec /x failed with $($u.ExitCode); see $uninstallLog" }
  $Installed = $false
  if (Test-Path -LiteralPath $TrayExe) { throw "uninstall left $TrayExe" }
  if (Test-Path -LiteralPath $Shortcut) { throw "uninstall left $Shortcut" }
  Write-Host "PASS: clean MSI install, Start menu tray, first-run Demo, Ask, Status, Stop, Retry, Quit, external brain and CLI"
} finally {
  Restore-Env
  if ($AppPid) {
    $app = Get-Process -Id $AppPid -ErrorAction SilentlyContinue
    if ($app) {
      try { Post-TrayCommand 1005 } catch { }
      Start-Sleep -Milliseconds 500
      if (Get-Process -Id $AppPid -ErrorAction SilentlyContinue) { Stop-Process -Id $AppPid -Force -ErrorAction SilentlyContinue }
    }
  }
  if ($BrainPid -and (Get-Process -Id $BrainPid -ErrorAction SilentlyContinue)) {
    Stop-Process -Id $BrainPid -Force -ErrorAction SilentlyContinue
  }
  if ($External -and (Get-Process -Id $External.Id -ErrorAction SilentlyContinue)) {
    Stop-Process -Id $External.Id -Force -ErrorAction SilentlyContinue
  }
  if ($Installed) {
    Start-Process msiexec.exe -Wait -PassThru -ArgumentList "/x `"$Msi`" /qn /norestart" | Out-Null
  }
}
