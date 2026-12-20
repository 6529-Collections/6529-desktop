# Closes a running 6529 Desktop the normal way (Windows).
#
#   powershell -NoProfile -File dev/close-app.ps1 -AppPid <pid> [-TimeoutSec 10] [-Force]
#
# Posts WM_CLOSE to the process's main window, found by its window class
# ("Tauri Window"), and waits for the process to exit. That is the path a
# click on the window's close button takes (CloseRequested, then the host
# stops the web server and 6529 Core). With -Force, a process still running
# after the timeout is ended with `taskkill /T /F` (the job object then ends
# the children).
#
# Do not use (Get-Process).CloseMainWindow(): .NET picks the first visible,
# unowned window in z-order, which is one of the app's hidden helper windows
# whenever the real window is behind another one. Since the close-forwarding
# fix (src-tauri/src/window.rs, close_forwarding) that also closes the app,
# but older builds just destroyed the helper and stayed open.
#
# Exit code: 0 closed, 1 still running (without -Force), 2 no such process
# or no app window.
param(
  [Parameter(Mandatory = $true)][int]$AppPid,
  [int]$TimeoutSec = 10,
  [switch]$Force
)

Add-Type @'
using System; using System.Text; using System.Runtime.InteropServices;
public static class Desktop6529Close {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  public static int Close(uint target) {
    int n = 0;
    EnumWindows((h, l) => {
      uint p; GetWindowThreadProcessId(h, out p);
      if (p == target) {
        var sb = new StringBuilder(64); GetClassName(h, sb, 64);
        if (sb.ToString() == "Tauri Window") { PostMessage(h, 0x0010, IntPtr.Zero, IntPtr.Zero); n++; }
      }
      return true;
    }, IntPtr.Zero);
    return n;
  }
}
'@

if (-not (Get-Process -Id $AppPid -ErrorAction SilentlyContinue)) {
  Write-Output "no process $AppPid"
  exit 2
}
$sent = [Desktop6529Close]::Close([uint32]$AppPid)
if ($sent -eq 0) {
  Write-Output "process $AppPid has no 'Tauri Window'"
  if (-not $Force) { exit 2 }
} else {
  Write-Output "WM_CLOSE posted to $sent window(s)"
}
$deadline = (Get-Date).AddSeconds($TimeoutSec)
while ((Get-Date) -lt $deadline) {
  if (-not (Get-Process -Id $AppPid -ErrorAction SilentlyContinue)) {
    Write-Output "closed"
    exit 0
  }
  Start-Sleep -Milliseconds 250
}
if ($Force) {
  & taskkill.exe /PID $AppPid /T /F | Out-Null
  Write-Output "still running after $TimeoutSec s: killed (taskkill /T /F)"
  exit 0
}
Write-Output "still running after $TimeoutSec s"
exit 1
