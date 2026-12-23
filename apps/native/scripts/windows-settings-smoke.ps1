# Opens every Settings category and every provider tab in the real app on a real
# Windows desktop and fails if the app dies. The UI tests draw on GPUI's test platform, so nothing
# else in CI runs DirectX, DirectWrite and the window procedure behind these
# pages. Writes a screenshot per page, the app's log and a minidump to $Out.
#   -Exe   the wks-native.exe to run, with an owned backend in its own folder
param(
    [Parameter(Mandatory)][string]$Exe,
    [string]$Out = 'windows-settings-smoke',
    [int]$Width = 1000,
    [int]$Height = 740
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$Exe = (Resolve-Path $Exe).Path
$Out = (New-Item -ItemType Directory -Force -Path $Out).FullName
$data = (New-Item -ItemType Directory -Force -Path (Join-Path $Out 'data')).FullName

$wer = 'HKLM:\SOFTWARE\Microsoft\Windows\Windows Error Reporting\LocalDumps\wks-native.exe'
New-Item -Force -Path $wer | Out-Null
New-ItemProperty -Force -Path $wer -Name DumpFolder -PropertyType ExpandString -Value $Out | Out-Null
New-ItemProperty -Force -Path $wer -Name DumpType -PropertyType DWord -Value 1 | Out-Null

Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class Desk {
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int L, T, R, B; }
    [StructLayout(LayoutKind.Sequential)] public struct Point { public int X, Y; }
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out Rect r);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref Point p);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr h, int x, int y, int w, int t, bool r);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out Rect r);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint f, int x, int y, int d, UIntPtr e);
    [DllImport("user32.dll")] public static extern void keybd_event(byte k, byte s, uint f, UIntPtr e);
    public static void Key(byte k) { keybd_event(k, 0, 0, UIntPtr.Zero); keybd_event(k, 0, 2, UIntPtr.Zero); }
    public static void Chord(byte m, byte k) { keybd_event(m, 0, 0, UIntPtr.Zero); Key(k); keybd_event(m, 0, 2, UIntPtr.Zero); }
    public static void Click() { mouse_event(2, 0, 0, 0, UIntPtr.Zero); mouse_event(4, 0, 0, 0, UIntPtr.Zero); }
    public static void Wheel(int d) { mouse_event(0x0800, 0, 0, d, UIntPtr.Zero); }
}
'@
[Desk]::SetProcessDPIAware() | Out-Null

$app = Start-Process -FilePath $Exe -PassThru -ArgumentList @('--rust-local-dir', "`"$data`"", '--no-claude-hooks')
$null = $app.Handle  # keeps ExitCode readable after exit
$window = [IntPtr]::Zero

# Clicks a point given in the app's own (unscaled) layout coordinates.
function Click-At([int]$X, [int]$Y) {
    $scale = [Desk]::GetDpiForWindow($window) / 96
    $at = New-Object Desk+Point
    $at.X = [int]($X * $scale); $at.Y = [int]($Y * $scale)
    [Desk]::ClientToScreen($window, [ref]$at) | Out-Null
    [Desk]::SetCursorPos($at.X, $at.Y) | Out-Null
    Start-Sleep -Milliseconds 700  # let the previous hover's tooltip go
    [Desk]::Click()
}

function Save-Page([string]$Name) {
    Start-Sleep -Milliseconds 1500
    if ($app.HasExited) {
        # WER writes the dump after the process is gone from our view.
        Start-Sleep -Seconds 5
        throw ("wks-native died on {0}: exit 0x{1:x8}" -f $Name, $app.ExitCode)
    }
    $r = New-Object Desk+Rect
    [Desk]::GetWindowRect($window, [ref]$r) | Out-Null
    $image = New-Object System.Drawing.Bitmap ($r.R - $r.L), ($r.B - $r.T)
    $g = [System.Drawing.Graphics]::FromImage($image)
    $g.CopyFromScreen($r.L, $r.T, 0, 0, $image.Size)
    $image.Save((Join-Path $Out "$Name.png"))
    $g.Dispose(); $image.Dispose()
    "ok: $Name"
}

try {
    foreach ($i in 1..60) {
        Start-Sleep -Seconds 1
        $app.Refresh()
        if ($app.HasExited) { throw ("wks-native died at launch: exit 0x{0:x8}" -f $app.ExitCode) }
        if ($app.MainWindowHandle -ne [IntPtr]::Zero) { $window = $app.MainWindowHandle; break }
    }
    if ($window -eq [IntPtr]::Zero) { throw 'wks-native opened no window' }
    Start-Sleep -Seconds 8
    # Size the client area: the window adds invisible resize borders to it.
    $outer = New-Object Desk+Rect; $inner = New-Object Desk+Rect
    [Desk]::GetWindowRect($window, [ref]$outer) | Out-Null
    [Desk]::GetClientRect($window, [ref]$inner) | Out-Null
    [Desk]::MoveWindow($window, 0, 0, $Width + ($outer.R - $outer.L) - $inner.R,
        $Height + ($outer.B - $outer.T) - $inner.B, $true) | Out-Null
    [Desk]::SetForegroundWindow($window) | Out-Null
    Save-Page '00-start'

    # Ctrl+, opens Settings on General; j steps to the next category.
    [Desk]::Chord(0x11, 0xBC)
    $pages = 'general', 'appearance', 'themes', 'chat', 'keyboard',
        'providers', 'assistant', 'background', 'integrations', 'remote', 'about'
    $n = 0
    foreach ($page in $pages) {
        if ($n -gt 0) { [Desk]::Key(0x4A) }
        $n++
        Save-Page ('{0:00}-{1}' -f $n, $page)
        # Draw what is below the fold too, then return to the top.
        [Desk]::SetCursorPos([int]($Width * 0.7), [int]($Height * 0.7)) | Out-Null
        foreach ($i in 1..15) { [Desk]::Wheel(-240); Start-Sleep -Milliseconds 30 }
        Save-Page ('{0:00}-{1}-end' -f $n, $page)
        foreach ($i in 1..15) { [Desk]::Wheel(240); Start-Sleep -Milliseconds 30 }
        if ($page -ne 'providers') { continue }
        # Each tab loads that provider's models by running its CLI. The tab bar's
        # place holds for a 1000 px wide window with the default sidebar and the
        # caption the app draws on Windows (WKS_NATIVE_CAPTION=1 shows it on Linux).
        foreach ($tab in @(@('claude', 540), @('codex', 690), @('antigravity', 795), @('general', 440), @('codex-again', 690))) {
            Click-At $tab[1] 259
            Save-Page "tab-$($tab[0])"
            Start-Sleep -Seconds 4
            Save-Page "tab-$($tab[0])-loaded"
        }
        $tabs = @(Get-ChildItem $Out -Filter 'tab-*-loaded.png' | Get-FileHash |
            Select-Object -ExpandProperty Hash -Unique).Count
        if ($tabs -lt 4) { throw "only $tabs distinct provider tabs drew; the clicks missed them" }
    }
    # Every page must have drawn something of its own: keys that never reached
    # the app would otherwise pass as pictures of the start screen.
    $distinct = @(Get-ChildItem $Out -Filter '*.png' | Where-Object Name -Match '^\d\d-(?!.*-end)' |
        Get-FileHash | Select-Object -ExpandProperty Hash -Unique).Count
    if ($distinct -lt $pages.Count) { throw "only $distinct distinct pages drawn; Settings was not driven" }
    "all $($pages.Count) Settings pages drew"
} finally {
    if (-not $app.HasExited) { $app.Kill(); $app.WaitForExit() }
    $log = Join-Path $data 'logs\wks-native.log'
    if (Test-Path $log) {
        Copy-Item $log $Out
        Select-String -Path $log -Pattern 'panic' -Context 0, 40 | Select-Object -First 3 | Out-String -Width 400
    }
    Get-WinEvent -FilterHashtable @{ LogName = 'Application'; ProviderName = 'Application Error' } -MaxEvents 3 -ErrorAction SilentlyContinue |
        ForEach-Object { $_.Message }
    Remove-Item -Recurse -Force $data -ErrorAction SilentlyContinue
}
