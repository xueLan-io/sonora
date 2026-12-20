param([Parameter(Mandatory=$true)][int]$TargetPid)
Add-Type @"
using System; using System.Text; using System.Runtime.InteropServices; using System.Collections.Generic;
public class LW {
  public delegate bool Proc(IntPtr h, IntPtr p);
  [DllImport("user32.dll")] public static extern bool EnumWindows(Proc cb, IntPtr p);
  [DllImport("user32.dll")] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint p);
  [StructLayout(LayoutKind.Sequential)] public struct R { public int L,T,Rr,B; }
  public static List<string> Find(uint pid) {
    var r = new List<string>();
    EnumWindows((h,p) => {
      uint id; GetWindowThreadProcessId(h, out id);
      if (id==pid) {
        var s=new StringBuilder(256); GetWindowText(h,s,256);
        R rc; GetWindowRect(h, out rc);
        r.Add(h+"|vis="+IsWindowVisible(h)+"|"+(rc.Rr-rc.L)+"x"+(rc.B-rc.T)+"|"+s.ToString());
      }
      return true;
    }, IntPtr.Zero);
    return r;
  }
}
"@
[LW]::Find([uint32]$TargetPid) | ForEach-Object { Write-Output $_ }
