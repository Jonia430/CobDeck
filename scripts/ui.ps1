# Driver for the real CobDeck window used by scripts\smoke.ps1 and by hand.
#
#   .\scripts\ui.ps1 -Action wait
#   .\scripts\ui.ps1 -Action shot   -Out target\smoke\startup.png
#   .\scripts\ui.ps1 -Action click  -X 120 -Y 300
#   .\scripts\ui.ps1 -Action type   -Text "needle"
#   .\scripts\ui.ps1 -Action scroll -X 1500 -Y 400 -Y2 -300
#   .\scripts\ui.ps1 -Action key    -Keys "^+p"
#
# Coordinates are window-relative physical pixels (the same units Task Manager
# reports for the window rectangle). The process is made PerMonitorV2 aware, so
# on a scaled display the numbers match what a screenshot shows.
#
# This script only drives the window through Win32 input messages; it never
# reads application state. It requires an interactive desktop session.
param(
    [Parameter(Mandatory = $true)]
    [ValidateSet('wait', 'rect', 'shot', 'focus', 'click', 'dclick', 'rightclick', 'move', 'drag', 'key', 'type', 'paste', 'scroll', 'kill')]
    [string]$Action,
    [int]$X = 0,
    [int]$Y = 0,
    [int]$X2 = 0,
    [int]$Y2 = 0,
    [string]$Out = '',
    [string]$Keys = '',
    [string]$Text = '',
    [int]$WaitMs = 700,
    # Hold the button at the end point before releasing. A drag that leaves the
    # window needs this: the app starts staging the native drag after the
    # pointer exits, and the release must not arrive first.
    [int]$HoldMs = 0,
    [int]$IntervalMs = 60,
    [int]$TimeoutMs = 30000,
    # Alternate the wheel direction on every tick. A long one-way scroll stops
    # repainting once it reaches the end of the list, which undercounts the
    # frame budget; alternating keeps every tick meaningful.
    [switch]$Alternate,
    [string]$ProcessName = 'cobdeck',
    [int]$ProcessId = 0
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName System.Windows.Forms
if (-not ('CobUi' -as [type])) {
    Add-Type @"
using System;
using System.Runtime.InteropServices;
public class CobUi {
  public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc cb, IntPtr lParam);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int cmd);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, uint dx, uint dy, uint d, IntPtr e);
  [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
  [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr hWnd);
  public struct RECT { public int Left, Top, Right, Bottom; }
  public static void MakeDpiAware() { SetProcessDpiAwarenessContext((IntPtr)(-4)); }
  public static IntPtr Find(uint target) {
    IntPtr found = IntPtr.Zero;
    int best = 0;
    RECT r;
    EnumWindows((h, l) => {
      uint pid;
      GetWindowThreadProcessId(h, out pid);
      if (pid == target && IsWindowVisible(h) && GetWindowRect(h, out r)) {
        int area = (r.Right - r.Left) * (r.Bottom - r.Top);
        if (area > best) { best = area; found = h; }
      }
      return true;
    }, IntPtr.Zero);
    return found;
  }
  public static void Down() { mouse_event(2, 0, 0, 0, IntPtr.Zero); }
  public static void Up() { mouse_event(4, 0, 0, 0, IntPtr.Zero); }
  public static void RightDown() { mouse_event(8, 0, 0, 0, IntPtr.Zero); }
  public static void RightUp() { mouse_event(16, 0, 0, 0, IntPtr.Zero); }
  public static void Move(int x, int y) { SetCursorPos(x, y); }
  public static void Wheel(int delta) { mouse_event(0x0800, 0, 0, (uint)delta, IntPtr.Zero); }
}
"@
}
[CobUi]::MakeDpiAware()

function Find-CobWindow([int]$timeoutMs) {
    $deadline = (Get-Date).AddMilliseconds($timeoutMs)
    while ((Get-Date) -lt $deadline) {
        $proc = $null
        if ($ProcessId -ne 0) {
            $proc = Get-Process -Id $ProcessId -ErrorAction SilentlyContinue
        } else {
            $proc = Get-Process -Name $ProcessName -ErrorAction SilentlyContinue |
                Sort-Object StartTime | Select-Object -Last 1
        }
        if ($proc) {
            $handle = [CobUi]::Find([uint32]$proc.Id)
            if ($handle -ne [IntPtr]::Zero) {
                return @{ Process = $proc; Handle = $handle }
            }
        }
        Start-Sleep -Milliseconds 200
    }
    return $null
}

if ($Action -eq 'kill') {
    if ($ProcessId -ne 0) {
        Stop-Process -Id $ProcessId -Force -ErrorAction SilentlyContinue
    } else {
        Get-Process -Name $ProcessName -ErrorAction SilentlyContinue | Stop-Process -Force
    }
    Write-Output 'killed'
    exit 0
}

$found = Find-CobWindow $(if ($Action -eq 'wait') { $TimeoutMs } else { 5000 })
if (-not $found) {
    throw "no visible $ProcessName window"
}
$proc = $found.Process
$h = $found.Handle
$r = New-Object CobUi+RECT
[void][CobUi]::GetWindowRect($h, [ref]$r)
$w = $r.Right - $r.Left
$ht = $r.Bottom - $r.Top
$dpi = [CobUi]::GetDpiForWindow($h)

function Focus-Window {
    [void][CobUi]::ShowWindow($h, 9)
    [void][CobUi]::SetForegroundWindow($h)
    Start-Sleep -Milliseconds 300
}
function Abs([int]$ax, [int]$ay) {
    return @(($r.Left + $ax), ($r.Top + $ay))
}

switch ($Action) {
    'wait' {
        Write-Output "ready pid=$($proc.Id) origin=$($r.Left),$($r.Top) size=${w}x${ht} dpi=$dpi"
    }
    'rect' {
        Focus-Window
        Write-Output "pid=$($proc.Id) origin=$($r.Left),$($r.Top) size=${w}x${ht} dpi=$dpi"
    }
    'focus' {
        Focus-Window
        Write-Output "focus=$($proc.Id)"
    }
    'shot' {
        if (-not $Out) { $Out = 'shot.png' }
        Focus-Window
        Start-Sleep -Milliseconds 250
        $bmp = New-Object System.Drawing.Bitmap $w, $ht
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        $g.CopyFromScreen($r.Left, $r.Top, 0, 0, (New-Object System.Drawing.Size $w, $ht))
        $g.Dispose()
        $path = if ([System.IO.Path]::IsPathRooted($Out)) {
            [System.IO.Path]::GetFullPath($Out)
        } else {
            [System.IO.Path]::GetFullPath((Join-Path (Get-Location) $Out))
        }
        $dir = [System.IO.Path]::GetDirectoryName($path)
        if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Force $dir | Out-Null }
        $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
        $bmp.Dispose()
        Write-Output "out=$path origin=$($r.Left),$($r.Top) size=${w}x${ht} dpi=$dpi"
    }
    'click' {
        Focus-Window
        $p = Abs $X $Y
        [CobUi]::Move($p[0], $p[1])
        Start-Sleep -Milliseconds 120
        [CobUi]::Down()
        Start-Sleep -Milliseconds 60
        [CobUi]::Up()
        Start-Sleep -Milliseconds $WaitMs
        Write-Output "click=$X,$Y abs=$($p[0]),$($p[1])"
    }
    'dclick' {
        Focus-Window
        $p = Abs $X $Y
        [CobUi]::Move($p[0], $p[1])
        Start-Sleep -Milliseconds 100
        [CobUi]::Down(); Start-Sleep -Milliseconds 50; [CobUi]::Up()
        Start-Sleep -Milliseconds 80
        [CobUi]::Down(); Start-Sleep -Milliseconds 50; [CobUi]::Up()
        Start-Sleep -Milliseconds $WaitMs
        Write-Output "dclick=$X,$Y"
    }
    'rightclick' {
        Focus-Window
        $p = Abs $X $Y
        [CobUi]::Move($p[0], $p[1])
        Start-Sleep -Milliseconds 120
        [CobUi]::RightDown()
        Start-Sleep -Milliseconds 60
        [CobUi]::RightUp()
        Start-Sleep -Milliseconds $WaitMs
        Write-Output "rightclick=$X,$Y"
    }
    'move' {
        $p = Abs $X $Y
        [CobUi]::Move($p[0], $p[1])
        Start-Sleep -Milliseconds $WaitMs
        Write-Output "move=$X,$Y abs=$($p[0]),$($p[1])"
    }
    'drag' {
        Focus-Window
        $a = Abs $X $Y
        $b = Abs $X2 $Y2
        [CobUi]::Move($a[0], $a[1])
        Start-Sleep -Milliseconds 200
        [CobUi]::Down()
        Start-Sleep -Milliseconds 150
        $steps = 16
        for ($i = 1; $i -le $steps; $i++) {
            $sx = $a[0] + [int](($b[0] - $a[0]) * $i / $steps)
            $sy = $a[1] + [int](($b[1] - $a[1]) * $i / $steps)
            [CobUi]::Move($sx, $sy)
            Start-Sleep -Milliseconds 35
        }
        Start-Sleep -Milliseconds 150
        if ($HoldMs -gt 0) { Start-Sleep -Milliseconds $HoldMs }
        [CobUi]::Up()
        Start-Sleep -Milliseconds $WaitMs
        Write-Output "drag=$X,$Y -> $X2,$Y2"
    }
    'key' {
        Focus-Window
        [System.Windows.Forms.SendKeys]::SendWait($Keys)
        Start-Sleep -Milliseconds $WaitMs
        Write-Output "key=$Keys"
    }
    'type' {
        Focus-Window
        [System.Windows.Forms.SendKeys]::SendWait($Text)
        Start-Sleep -Milliseconds $WaitMs
        Write-Output "type=$Text"
    }
    'paste' {
        Focus-Window
        Set-Clipboard -Value $Text
        [System.Windows.Forms.SendKeys]::SendWait('^v')
        Start-Sleep -Milliseconds $WaitMs
        Write-Output "paste=$Text"
    }
    'scroll' {
        Focus-Window
        $p = Abs $X $Y
        [CobUi]::Move($p[0], $p[1])
        $delta = if ($Y2 -lt 0) { -120 } else { 120 }
        for ($i = 0; $i -lt [Math]::Abs($Y2); $i++) {
            $tick = $delta
            if ($Alternate -and ($i % 2 -eq 1)) { $tick = -$delta }
            [CobUi]::Wheel($tick)
            Start-Sleep -Milliseconds $IntervalMs
        }
        Start-Sleep -Milliseconds $WaitMs
        Write-Output "scroll=$X,$Y ticks=$Y2"
    }
    default { throw "unknown action $Action" }
}
