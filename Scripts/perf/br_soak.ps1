# SPDX-License-Identifier: AGPL-3.0-only
# BetterRecall soak logger: CPU %, working set and private bytes of the agent, worker, UI and MCP relay,
# plus system CPU and memory, one wide CSV row per sample. Meant for long runs (days) at fast rates (500 ms).
#
# Standalone: Windows PowerShell 5.1 and the C# compiler of .NET Framework (Add-Type), both part of Windows.
# Process figures come from one NtQuerySystemInformation call per sample: no process handle is opened (the
# agent's memory isolation does not matter) and no file of the app is read; nothing under
# %LOCALAPPDATA%\BetterRecall is touched. GPU engine use per process comes from the "GPU Engine"
# performance counters and GPU/NPU memory per process from the "GPU Process Memory" counters, both read every
# -GpuEveryMs (cheaper than every sample). OpenVINO GPU and NPU work runs on the Compute engine type, so it has
# its own column; NPU memory shows in the gpuded/gpushr columns (the NPU is one more adapter LUID).
#
# Usage (any user; run as SYSTEM from a startup task for multi-day runs):
#   powershell -NoProfile -ExecutionPolicy Bypass -File br_soak.ps1 -IntervalMs 500 -Label day -Build 0.4.5-beta.part2 -OutDir C:\perf\soak
#   -Hours 0 (default) runs until stopped; -Hours 0.01 for a smoke test.
# Output: <OutDir>\br-soak-<host>-<label>-<yyyyMMdd>.csv, a new file each day (append if it exists).
# Columns: time, then per role (agent, worker, ui, mcp) n (process count), pid, cpu (% of all cores),
# ws_mb, wsp_mb (private working set), priv_mb (private bytes / commit), handles, threads, gpu3d, gpuvid,
# gpucomp (% of one engine), gpuded_mb, gpushr_mb (dedicated and shared GPU+NPU memory, all adapters; these five
# only on GPU sample rows), then total_* (agent+worker+ui), sys_cpu, sys_avail_mb, sys_commit_mb,
# sys_commit_limit_mb, and adapters (per adapter LUID "luid=dedicated/shared" MB, ";"-separated, GPU sample rows
# only; PowerShell has no cheap GPU/NPU classifier, so match the LUID with Task Manager or dxdiag).
# For the agent private-memory soak (0.4.6 L9) use -IntervalMs 60000.

param(
    [int]$IntervalMs = 500,
    [int]$GpuEveryMs = 5000,
    [double]$Hours = 0,
    [string]$Label = "run",
    [string]$Build = "",
    [string]$OutDir = ""
)

$ErrorActionPreference = "Stop"
if (-not $OutDir) { $OutDir = Join-Path ([Environment]::GetFolderPath("Desktop")) "br-soak" }
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

Add-Type -Language CSharp -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

public static class BrSoak
{
    [DllImport("ntdll.dll")] static extern int NtQuerySystemInformation(int cls, IntPtr buf, int len, out int ret);
    [DllImport("kernel32.dll")] static extern bool GetSystemTimes(out long idle, out long kernel, out long user);
    [StructLayout(LayoutKind.Sequential)]
    class MEMSTAT { public uint dwLength = 64; public uint load; public ulong totalPhys, availPhys, totalPage, availPage, totalVirt, availVirt, availExt; }
    [DllImport("kernel32.dll")] static extern bool GlobalMemoryStatusEx([In, Out] MEMSTAT m);

    static readonly string[] Roles = { "agent", "worker", "ui", "mcp" };
    static int RoleOf(string image)
    {
        string n = image.ToLowerInvariant();
        if (n == "betterrecall.agent.exe" || n == "br-agent.exe") return 0;
        if (n == "betterrecall.worker.exe" || n == "br-worker.exe") return 1;
        if (n == "betterrecall.ui.exe" || n == "br-ui.exe") return 2;
        if (n == "betterrecall-mcp.exe") return 3;
        return -1;
    }

    class P { public int Role; public long Pid; public long Cpu; public long Ws, Wsp, Priv; public uint Handles, Threads; }

    static IntPtr buf = IntPtr.Zero; static int bufLen = 1 << 20;
    static List<P> Snapshot()
    {
        int ret;
        while (true)
        {
            if (buf == IntPtr.Zero) buf = Marshal.AllocHGlobal(bufLen);
            int st = NtQuerySystemInformation(5, buf, bufLen, out ret);
            if (st == unchecked((int)0xC0000004)) { Marshal.FreeHGlobal(buf); buf = IntPtr.Zero; bufLen = Math.Max(bufLen * 2, ret + 65536); continue; }
            if (st != 0) throw new Exception("NtQuerySystemInformation 0x" + st.ToString("X"));
            break;
        }
        var list = new List<P>();
        int off = 0;
        while (true)
        {
            IntPtr e = buf + off;
            ushort nameLen = (ushort)Marshal.ReadInt16(e, 56);
            IntPtr namePtr = Marshal.ReadIntPtr(e, 64);
            if (nameLen > 0 && namePtr != IntPtr.Zero)
            {
                int role = RoleOf(Marshal.PtrToStringUni(namePtr, nameLen / 2));
                if (role >= 0)
                    list.Add(new P {
                        Role = role,
                        Pid = Marshal.ReadIntPtr(e, 80).ToInt64(),
                        Cpu = Marshal.ReadInt64(e, 40) + Marshal.ReadInt64(e, 48),
                        Threads = (uint)Marshal.ReadInt32(e, 4),
                        Wsp = Marshal.ReadInt64(e, 8),
                        Handles = (uint)Marshal.ReadInt32(e, 96),
                        Ws = Marshal.ReadInt64(e, 144),
                        Priv = Marshal.ReadInt64(e, 200),
                    });
            }
            int next = Marshal.ReadInt32(e, 0);
            if (next == 0) break;
            off += next;
        }
        return list;
    }

    // GPU: "Running time" (100 ns units) per engine instance pid_<pid>_..._engtype_<type>.
    static Dictionary<long, long[]> GpuRaw()
    {
        var d = new Dictionary<long, long[]>();
        try
        {
            var data = new PerformanceCounterCategory("GPU Engine").ReadCategory();
            var rt = data["Running time"];
            if (rt == null) return d;
            foreach (InstanceData inst in rt.Values)
            {
                string name = inst.InstanceName;
                if (!name.StartsWith("pid_")) continue;
                int us = name.IndexOf('_', 4);
                long pid; if (us < 0 || !long.TryParse(name.Substring(4, us - 4), out pid)) continue;
                int et = name.IndexOf("engtype_");
                if (et < 0) continue;
                string type = name.Substring(et + 8);
                int slot = type == "3D" ? 0 : (type.StartsWith("Video") ? 1 : (type.StartsWith("Compute") ? 2 : -1));
                if (slot < 0) continue;
                long[] v; if (!d.TryGetValue(pid, out v)) { v = new long[3]; d[pid] = v; }
                v[slot] += inst.RawValue;
            }
        }
        catch { }
        return d;
    }

    // GPU memory (bytes) per pid: [0] dedicated, [1] shared, summed over adapters (GPU and NPU).
    static Dictionary<long, long[]> GpuMemRaw()
    {
        var d = new Dictionary<long, long[]>();
        try
        {
            var data = new PerformanceCounterCategory("GPU Process Memory").ReadCategory();
            string[] names = { "Dedicated Usage", "Shared Usage" };
            for (int slot = 0; slot < 2; slot++)
            {
                var c = data[names[slot]];
                if (c == null) continue;
                foreach (InstanceData inst in c.Values)
                {
                    string name = inst.InstanceName;
                    if (!name.StartsWith("pid_")) continue;
                    int us = name.IndexOf('_', 4);
                    long pid; if (us < 0 || !long.TryParse(name.Substring(4, us - 4), out pid)) continue;
                    long[] v; if (!d.TryGetValue(pid, out v)) { v = new long[2]; d[pid] = v; }
                    v[slot] += inst.RawValue;
                }
            }
        }
        catch { }
        return d;
    }

    // Per adapter LUID totals as "luid_0x.._0x..=<dedicated>/<shared>" MB, ";"-separated.
    static string AdapterMem()
    {
        var d = new SortedDictionary<string, long[]>();
        try
        {
            var data = new PerformanceCounterCategory("GPU Adapter Memory").ReadCategory();
            string[] names = { "Dedicated Usage", "Shared Usage" };
            for (int slot = 0; slot < 2; slot++)
            {
                var c = data[names[slot]];
                if (c == null) continue;
                foreach (InstanceData inst in c.Values)
                {
                    string name = inst.InstanceName;
                    int ph = name.IndexOf("_phys_");
                    string key = ph > 0 ? name.Substring(0, ph) : name;
                    long[] v; if (!d.TryGetValue(key, out v)) { v = new long[2]; d[key] = v; }
                    v[slot] += inst.RawValue;
                }
            }
        }
        catch { }
        var sb = new StringBuilder();
        foreach (var kv in d)
        {
            if (sb.Length > 0) sb.Append(';');
            sb.Append(kv.Key).Append('=').Append(kv.Value[0] / 1048576).Append('/').Append(kv.Value[1] / 1048576);
        }
        return sb.ToString();
    }

    static string F(double v) { return v.ToString("0.##", System.Globalization.CultureInfo.InvariantCulture); }

    public static void Run(int intervalMs, int gpuEveryMs, double hours, string label, string build, string outDir)
    {
        int cores = Environment.ProcessorCount;
        const double MB = 1048576.0;
        var sw = Stopwatch.StartNew();
        long endMs = hours > 0 ? (long)(hours * 3600000) : long.MaxValue;
        Dictionary<long, long> prevCpu = new Dictionary<long, long>();
        long prevTicks = 0;
        long pIdle = 0, pKern = 0, pUser = 0;
        GetSystemTimes(out pIdle, out pKern, out pUser);
        Dictionary<long, long[]> prevGpu = GpuRaw(); long prevGpuTicks = DateTime.UtcNow.Ticks; long nextGpuMs = gpuEveryMs;
        string day = null; StreamWriter w = null; long lastFlushMs = 0;
        string header = "time,label,build";
        foreach (var r in Roles) header += string.Format(",{0}_n,{0}_pid,{0}_cpu,{0}_ws_mb,{0}_wsp_mb,{0}_priv_mb,{0}_handles,{0}_threads,{0}_gpu3d,{0}_gpuvid,{0}_gpucomp,{0}_gpuded_mb,{0}_gpushr_mb", r);
        header += ",total_cpu,total_ws_mb,total_wsp_mb,total_priv_mb,sys_cpu,sys_avail_mb,sys_commit_mb,sys_commit_limit_mb,adapters";
        var ms = new MEMSTAT();
        long tick = 0;
        Console.CancelKeyPress += (s, e) => { e.Cancel = true; endMs = 0; };
        try
        {
            while (sw.ElapsedMilliseconds < endMs)
            {
                DateTime now = DateTime.Now;
                string today = now.ToString("yyyyMMdd");
                if (today != day)
                {
                    if (w != null) w.Dispose();
                    string path = Path.Combine(outDir, string.Format("br-soak-{0}-{1}-{2}.csv", Environment.MachineName, label, today));
                    bool exists = File.Exists(path);
                    w = new StreamWriter(new FileStream(path, FileMode.Append, FileAccess.Write, FileShare.Read), new UTF8Encoding(false));
                    if (!exists) w.WriteLine(header);
                    day = today;
                    Console.WriteLine("writing " + path);
                }
                long ticks = DateTime.UtcNow.Ticks;
                var procs = Snapshot();
                long idle, kern, user; GetSystemTimes(out idle, out kern, out user);
                double sysCpu = 0; long dk = (kern - pKern) + (user - pUser);
                if (dk > 0) sysCpu = 100.0 * (dk - (idle - pIdle)) / dk;
                pIdle = idle; pKern = kern; pUser = user;
                GlobalMemoryStatusEx(ms);

                Dictionary<long, long[]> gpuNow = null, gpuMem = null; string adapters = ""; double gpuSpan = 0;
                if (sw.ElapsedMilliseconds >= nextGpuMs)
                {
                    gpuMem = GpuMemRaw(); adapters = AdapterMem();
                    gpuNow = GpuRaw(); long gt = DateTime.UtcNow.Ticks; gpuSpan = gt - prevGpuTicks; prevGpuTicks = gt;
                    nextGpuMs = sw.ElapsedMilliseconds + gpuEveryMs;
                }

                var sb = new StringBuilder(512);
                sb.Append(now.ToString("yyyy-MM-dd HH:mm:ss.fff")).Append(',').Append(label).Append(',').Append(build);
                double tCpu = 0, tWs = 0, tWsp = 0, tPriv = 0; bool cpuKnown = prevTicks > 0;
                var newCpu = new Dictionary<long, long>();
                for (int role = 0; role < Roles.Length; role++)
                {
                    int n = 0; long pid = 0; double cpu = 0, ws = 0, wsp = 0, priv = 0; long h = 0, th = 0; double g3 = 0, gv = 0, gc = 0, gded = 0, gshr = 0;
                    foreach (var p in procs)
                    {
                        if (p.Role != role) continue;
                        n++; if (pid == 0) pid = p.Pid;
                        newCpu[p.Pid] = p.Cpu;
                        long pc;
                        if (prevTicks > 0 && prevCpu.TryGetValue(p.Pid, out pc) && ticks > prevTicks)
                            cpu += 100.0 * (p.Cpu - pc) / (ticks - prevTicks) / cores;
                        ws += p.Ws / MB; wsp += p.Wsp / MB; priv += p.Priv / MB; h += p.Handles; th += p.Threads;
                        if (gpuNow != null && gpuSpan > 0)
                        {
                            long[] a, b;
                            if (gpuNow.TryGetValue(p.Pid, out a) && prevGpu.TryGetValue(p.Pid, out b))
                            { g3 += 100.0 * (a[0] - b[0]) / gpuSpan; gv += 100.0 * (a[1] - b[1]) / gpuSpan; gc += 100.0 * (a[2] - b[2]) / gpuSpan; }
                            long[] m;
                            if (gpuMem != null && gpuMem.TryGetValue(p.Pid, out m)) { gded += m[0] / MB; gshr += m[1] / MB; }
                        }
                    }
                    sb.Append(',').Append(n).Append(',').Append(n > 0 ? pid.ToString() : "")
                      .Append(',').Append(n > 0 && prevTicks > 0 ? F(cpu) : "")
                      .Append(',').Append(n > 0 ? F(ws) : "").Append(',').Append(n > 0 ? F(wsp) : "").Append(',').Append(n > 0 ? F(priv) : "")
                      .Append(',').Append(n > 0 ? h.ToString() : "").Append(',').Append(n > 0 ? th.ToString() : "")
                      .Append(',').Append(gpuNow != null && n > 0 ? F(g3) : "").Append(',').Append(gpuNow != null && n > 0 ? F(gv) : "")
                      .Append(',').Append(gpuNow != null && n > 0 ? F(gc) : "")
                      .Append(',').Append(gpuNow != null && n > 0 ? F(gded) : "").Append(',').Append(gpuNow != null && n > 0 ? F(gshr) : "");
                    if (role < 3) { tCpu += cpu; tWs += ws; tWsp += wsp; tPriv += priv; }
                }
                if (gpuNow != null) prevGpu = gpuNow;
                sb.Append(',').Append(cpuKnown ? F(tCpu) : "").Append(',').Append(F(tWs)).Append(',').Append(F(tWsp)).Append(',').Append(F(tPriv))
                  .Append(',').Append(F(sysCpu)).Append(',').Append(F(ms.availPhys / MB))
                  .Append(',').Append(F((ms.totalPage - ms.availPage) / MB)).Append(',').Append(F(ms.totalPage / MB))
                  .Append(',').Append(adapters);
                w.WriteLine(sb.ToString());
                prevCpu = newCpu; prevTicks = ticks;

                if (sw.ElapsedMilliseconds - lastFlushMs >= 10000) { w.Flush(); lastFlushMs = sw.ElapsedMilliseconds; }
                if (tick++ % Math.Max(1, 60000 / intervalMs) == 0)
                    Console.WriteLine("{0}  total ws {1:0} MB, private {2:0} MB, cpu {3:0.0}%  sys cpu {4:0}%  avail {5:0} MB",
                        now.ToString("HH:mm:ss"), tWs, tPriv, tCpu, sysCpu, ms.availPhys / MB);

                long sleep = intervalMs - (sw.ElapsedMilliseconds % intervalMs);
                Thread.Sleep((int)sleep);
            }
        }
        finally { if (w != null) w.Dispose(); }
    }
}
'@

Write-Host ("Logging every {0} ms to {1} ({2})" -f $IntervalMs, $OutDir, $(if ($Hours -gt 0) { "$Hours h" } else { "until stopped" }))
[BrSoak]::Run($IntervalMs, $GpuEveryMs, $Hours, $Label, $Build, $OutDir)
