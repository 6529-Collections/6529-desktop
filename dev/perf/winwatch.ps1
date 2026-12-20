# Prints one line per newly visible top-level window owned by a process whose
# image path starts with -PathPrefix: "<epoch ms>`t<pid>`t<class>`t<w>x<h>`t<title>".
# Polls every 20 ms for -Seconds.
param(
  [Parameter(Mandatory = $true)][string]$PathPrefix,
  [int]$Seconds = 120,
  [Parameter(Mandatory = $true)][string]$Out
)
Add-Type @"
using System; using System.Collections.Generic; using System.Runtime.InteropServices; using System.Text;
public static class WW {
  delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr h, uint cmd);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr h, int a, out int v, int s);
  [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint a, bool i, uint pid);
  [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
  [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern bool QueryFullProcessImageName(IntPtr h, uint f, StringBuilder s, ref uint n);
  static Dictionary<uint, string> paths = new Dictionary<uint, string>();
  static HashSet<IntPtr> seen = new HashSet<IntPtr>();
  static string PathOf(uint pid) {
    string p; if (paths.TryGetValue(pid, out p)) return p;
    p = "";
    IntPtr h = OpenProcess(0x1000, false, pid);
    if (h != IntPtr.Zero) { var sb = new StringBuilder(1024); uint n = 1024; if (QueryFullProcessImageName(h, 0, sb, ref n)) p = sb.ToString(); CloseHandle(h); }
    paths[pid] = p; return p;
  }
  public static List<string> Poll(string prefix) {
    var res = new List<string>();
    EnumWindows((h, l) => {
      if (seen.Contains(h) || !IsWindowVisible(h)) return true;
      if (GetWindow(h, 4) != IntPtr.Zero) return true; // owned
      int cloaked = 0; DwmGetWindowAttribute(h, 14, out cloaked, 4); if (cloaked != 0) return true;
      RECT r; GetWindowRect(h, out r); int w = r.R - r.L, hh = r.B - r.T; if (w < 200 || hh < 150) return true;
      uint pid; GetWindowThreadProcessId(h, out pid);
      if (!PathOf(pid).StartsWith(prefix, StringComparison.OrdinalIgnoreCase)) return true;
      seen.Add(h);
      var c = new StringBuilder(256); GetClassName(h, c, 256);
      var t = new StringBuilder(256); GetWindowText(h, t, 256);
      res.Add(pid + "\t" + c + "\t" + w + "x" + hh + "\t" + t);
      return true;
    }, IntPtr.Zero);
    return res;
  }
}
"@
Set-Content -Path "$Out.ready" -Value "ok"
$end = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() + $Seconds * 1000
while ([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() -lt $end) {
  foreach ($line in [WW]::Poll($PathPrefix)) {
    Add-Content -Path $Out -Value ("{0}`t{1}" -f [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds(), $line)
  }
  Start-Sleep -Milliseconds 20
}
