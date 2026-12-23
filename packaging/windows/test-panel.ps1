# Opens the quick panel with Win+V over Notepad and checks what it does.
param([Parameter(Mandatory)][string]$Executable)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
using System.Threading;
public static class Desk {
    [DllImport("user32.dll")] static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr extra);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr FindWindow(string kind, string title);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr window);
    public static void Press(params byte[] keys) {
        foreach (byte key in keys) { keybd_event(key, 0, 0, UIntPtr.Zero); Thread.Sleep(40); }
        Array.Reverse(keys);
        foreach (byte key in keys) { keybd_event(key, 0, 2, UIntPtr.Zero); Thread.Sleep(40); }
    }
    public static void Hold(byte modifier, byte key, int milliseconds) {
        keybd_event(modifier, 0, 0, UIntPtr.Zero);
        for (int held = 0; held < milliseconds; held += 40) { keybd_event(key, 0, 0, UIntPtr.Zero); Thread.Sleep(40); }
        keybd_event(key, 0, 2, UIntPtr.Zero);
        Thread.Sleep(40);
        keybd_event(modifier, 0, 2, UIntPtr.Zero);
    }
    public static bool PanelShown() {
        IntPtr window = FindWindow(null, "N4TSUCLIP quick panel");
        return window != IntPtr.Zero && IsWindowVisible(window);
    }
}
'@
$Win, $Ctrl, $Enter, $Escape = 0x5B, 0x11, 0x0D, 0x1B

function Save-Screen([string]$Name) {
    $area = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $image = [System.Drawing.Bitmap]::new($area.Width, $area.Height)
    [System.Drawing.Graphics]::FromImage($image).CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
    $image.Save((Join-Path $PWD "panel-$Name.png"))
}

function Wait-Panel([bool]$Shown, [string]$Step) {
    foreach ($try in 1..50) {
        if ([Desk]::PanelShown() -eq $Shown) { Start-Sleep -Milliseconds 700; return }
        Start-Sleep -Milliseconds 100
    }
    Save-Screen "failed"
    throw "$Step · the panel is $(if ($Shown) { 'missing' } else { 'still open' })"
}

# Without a rule, the firewall question for a new program would take the keyboard.
$null = New-NetFirewallRule -DisplayName 'Panel test' -Program (Resolve-Path $Executable).Path -Direction Inbound -Action Allow
$data = Join-Path $env:RUNNER_TEMP 'panel-profile'
$app = Start-Process (Resolve-Path $Executable) -ArgumentList "--data-dir `"$data`" --port 47990 --background" -PassThru
$notepad = Start-Process notepad -PassThru
Start-Sleep -Seconds 12
if ($app.HasExited) { throw "The app stopped with exit code $($app.ExitCode)" }
$notepad.Refresh()
$null = [Desk]::SetForegroundWindow($notepad.MainWindowHandle)
Start-Sleep -Seconds 1
Save-Screen "0-start"

[Desk]::Press($Win, 0x56)
Wait-Panel $true 'Win+V'
Save-Screen "1-clipboard"
[Desk]::Press($Win, 0x56)
Wait-Panel $false 'Win+V again'

[Desk]::Press($Win, 0x56)
Wait-Panel $true 'Win+V for GIFs'
[Desk]::Press($Ctrl, 0x33)
Start-Sleep -Seconds 6
Save-Screen "2-gifs"
[Desk]::Press($Escape)
Wait-Panel $false 'Escape'

# A kaomoji goes straight into Notepad, and the panel stays for the next one.
[Desk]::Press($Win, 0x56)
Wait-Panel $true 'Win+V for kaomoji'
[Desk]::Press($Ctrl, 0x34)
Start-Sleep -Seconds 1
[Desk]::Press($Enter)
Start-Sleep -Seconds 2
Save-Screen "3-kaomoji"
$stayed = [Desk]::PanelShown()
[Desk]::Press($Ctrl, 0x41)
[Desk]::Press($Ctrl, 0x43)
Start-Sleep -Seconds 1
$typed = Get-Clipboard -Raw
Write-Host "Typed into Notepad: $typed"
if (-not $typed) { throw 'The kaomoji did not reach Notepad' }
if (-not $stayed) { throw 'The panel closed after a kaomoji' }

# A held shortcut leaves no letters in the search, also when the main window is in front.
[Desk]::Press($Win, 0x56)
Wait-Panel $false 'Win+V after a kaomoji'
Start-Process (Resolve-Path $Executable) -ArgumentList "--data-dir `"$data`" --port 47990" -Wait
Start-Sleep -Seconds 3
[Desk]::Hold($Win, 0x56, 1200)
Wait-Panel $true 'Win+V held over the main window'
[Desk]::Press($Ctrl, 0x32)
Start-Sleep -Seconds 1
[Desk]::Press(0x51)
Save-Screen "5-held"
[Desk]::Press($Ctrl, 0x41)
[Desk]::Press($Ctrl, 0x43)
Start-Sleep -Seconds 1
$search = Get-Clipboard -Raw
Write-Host "Search after a held shortcut: $search"
if ($search -ne 'q') { throw 'The held shortcut typed into the search' }

Stop-Process $app
Start-Sleep -Seconds 1
[Desk]::Press($Win, 0x56)
Start-Sleep -Seconds 3
Save-Screen "4-app-closed"
if ([Desk]::PanelShown()) { throw 'The panel is open without the app' }
Stop-Process $notepad
