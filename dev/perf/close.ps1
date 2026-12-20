# WM_CLOSE to every visible top-level window of the processes under -PathPrefix
# (the user's close), wait up to 20 s for them to exit, else kill the tree we started.
param([Parameter(Mandatory = $true)][int]$RootPid, [Parameter(Mandatory = $true)][string]$PathPrefix, [int]$WaitMs = 20000)
Add-Type @"
using System; using System.Runtime.InteropServices;
public static class WC {
  delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr h, uint cmd);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, System.Text.StringBuilder s, int n);
  public static int Close(uint pid) {
    int n = 0;
    EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p);
      if (p == pid && IsWindowVisible(h) && GetWindow(h, 4) == IntPtr.Zero) {
        var c = new System.Text.StringBuilder(256); GetClassName(h, c, 256);
        var k = c.ToString();
        if (k == "Tauri Window" || k == "Chrome_WidgetWin_1") { PostMessage(h, 0x0010, IntPtr.Zero, IntPtr.Zero); n++; }
      }
      return true; }, IntPtr.Zero);
    return n;
  }
}
"@
function Ours { @(Get-CimInstance Win32_Process -Property ProcessId, ExecutablePath, Name, CommandLine | Where-Object { ($_.ExecutablePath -and $_.ExecutablePath.StartsWith($PathPrefix, [StringComparison]::OrdinalIgnoreCase)) -or $_.ProcessId -eq $RootPid -or ($_.Name -eq "msedgewebview2.exe" -and $_.CommandLine -like "*\io.6529.desktop\EBWebView*") }) }
$posted = [WC]::Close([uint32]$RootPid)
$sw = [Diagnostics.Stopwatch]::StartNew()
$forced = $false
while ((Get-Process -Id $RootPid -ErrorAction SilentlyContinue) -and $sw.ElapsedMilliseconds -lt $WaitMs) { Start-Sleep -Milliseconds 100 }
$rootExitMs = $sw.ElapsedMilliseconds
if (Get-Process -Id $RootPid -ErrorAction SilentlyContinue) { $forced = $true; taskkill /PID $RootPid /T /F | Out-Null }
Start-Sleep -Milliseconds 1500
$left = Ours | ForEach-Object { "$($_.Name):$($_.ProcessId)" }
@{ posted = $posted; rootExitMs = $rootExitMs; forced = $forced; leftover = @($left) } | ConvertTo-Json -Compress
