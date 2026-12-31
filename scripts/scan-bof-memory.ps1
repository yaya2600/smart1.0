#requires -Version 5.1
<#
.SYNOPSIS
  Memory-scan harness for the Specter BOF hardening.

.DESCRIPTION
  Attaches read-only to a running process, enumerates MEM_PRIVATE executable
  regions (the kind of page a naive in-memory BOF loader creates), and searches
  committed readable memory for the legacy plaintext BOF markers.

  Expected after the hardening:
    * the agent binary itself should show 0 legacy marker hits;
    * harness tests that intentionally claim the BOF object in memory will
      still show the object's own __imp_Beacon* import strings once loaded -
      that is inherent to the standard BOF format and is documented as a
      known limitation.

  Requires the target process to be owned by the same user / readable.

.PARAMETER ProcessName
  Process name without .exe (e.g. specter) or a numeric PID via -ProcessId.

.PARAMETER ProcessId
  Explicit PID.

.PARAMETER Patterns
  ASCII markers to search for (case-sensitive).

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\scan-bof-memory.ps1 -ProcessName specter
#>
param(
    [string]$ProcessName,
    [int]$ProcessId = 0,
    [string[]]$Patterns = @(
        'BeaconDataParse', 'BeaconDataInt', 'BeaconDataShort', 'BeaconDataExtract',
        'BeaconDataLength', 'BeaconPrintf', 'BeaconGetSpawnTo',
        'BeaconSpawnTemporaryProcess', 'BeaconInjectProcess',
        'BeaconInjectTemporaryProcess', 'BeaconCleanupProcess', 'BeaconIsAdmin',
        'BeaconUseToken', 'BeaconRevertToken',
        'SlEmitChunk', 'SlJobStopRequested', 'SlTcpListen', 'SlTcpOpen',
        'SlTransportSend', 'SlTransportRecv', 'BOF_CRASH_VEH', 'BOF: '
    )
)

$ErrorActionPreference = 'Stop'

if ($ProcessId -le 0) {
    if (-not $ProcessName) { throw 'specify -ProcessName or -ProcessId' }
    $p = Get-Process -Name $ProcessName -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $p) { throw "process not found: $ProcessName" }
    $ProcessId = $p.Id
}

Add-Type -TypeDefinition @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class BofMemScan
{
    [StructLayout(LayoutKind.Sequential)]
    struct MEMORY_BASIC_INFORMATION
    {
        public IntPtr BaseAddress;
        public IntPtr AllocationBase;
        public uint AllocationProtect;
        public IntPtr RegionSize;
        public uint State;
        public uint Protect;
        public uint Type;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern IntPtr OpenProcess(uint access, bool inherit, int pid);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern IntPtr VirtualQueryEx(IntPtr hProcess, IntPtr lpAddress, out MEMORY_BASIC_INFORMATION mbi, IntPtr dwLength);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool ReadProcessMemory(IntPtr hProcess, IntPtr lpBaseAddress, byte[] lpBuffer, IntPtr dwSize, out IntPtr lpNumberOfBytesRead);
    [DllImport("kernel32.dll")]
    static extern bool CloseHandle(IntPtr h);

    const uint PROCESS_QUERY_INFORMATION = 0x0400;
    const uint PROCESS_VM_READ = 0x0010;
    const uint MEM_COMMIT = 0x1000;
    const uint MEM_PRIVATE = 0x20000;

    static bool IsExec(uint p)
    {
        uint v = p & 0xFF;
        return v == 0x10 || v == 0x20 || v == 0x40 || v == 0x80;
    }

    static bool IsReadable(uint p)
    {
        uint v = p & 0xFF;
        return v == 0x02 || v == 0x04 || v == 0x08 || v == 0x20 || v == 0x40 || v == 0x80;
    }

    static string PName(uint p)
    {
        switch (p & 0xFF)
        {
            case 0x01: return "NOACCESS";
            case 0x02: return "R";
            case 0x04: return "RW";
            case 0x08: return "WC";
            case 0x10: return "X";
            case 0x20: return "RX";
            case 0x40: return "RWX";
            case 0x80: return "XWC";
            default: return "0x" + p.ToString("X");
        }
    }

    public static string Scan(int pid, string[] patterns)
    {
        var sb = new StringBuilder();
        IntPtr h = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid);
        if (h == IntPtr.Zero)
        {
            return "OpenProcess failed: " + Marshal.GetLastWin32Error() + " (access denied or process exited)";
        }
        try
        {
            var patBytes = new List<byte[]>();
            foreach (string s in patterns) patBytes.Add(Encoding.ASCII.GetBytes(s));

            long privateExec = 0;
            long scannedRegions = 0;
            long scannedBytes = 0;
            long[] hits = new long[patterns.Length];
            var execLines = new StringBuilder();
            const long MAX_SCAN_BYTES = 512L * 1024 * 1024;
            ulong cursor = 0;
            ulong limit = 0x7FFFFFFFFFFFUL;
            MEMORY_BASIC_INFORMATION mbi;
            IntPtr mbiSize = (IntPtr)Marshal.SizeOf(typeof(MEMORY_BASIC_INFORMATION));
            while (cursor < limit)
            {
                if (VirtualQueryEx(h, (IntPtr)(long)cursor, out mbi, mbiSize) == IntPtr.Zero) break;
                ulong baseAddr = (ulong)mbi.BaseAddress.ToInt64();
                long regionSize = mbi.RegionSize.ToInt64();
                if (regionSize <= 0) break;
                if (mbi.State == MEM_COMMIT && mbi.Type == MEM_PRIVATE && IsExec(mbi.Protect))
                {
                    privateExec++;
                    if (execLines.Length < 2000)
                    {
                        execLines.AppendLine(string.Format("  private-exec {0:X16} size=0x{1:X} prot={2}", baseAddr, regionSize, PName(mbi.Protect)));
                    }
                }
                if (mbi.State == MEM_COMMIT && IsReadable(mbi.Protect) && scannedBytes < MAX_SCAN_BYTES)
                {
                    scannedRegions++;
                    const int CHUNK = 1 << 20;
                    long remaining = regionSize;
                    long off = 0;
                    while (remaining > 0 && scannedBytes < MAX_SCAN_BYTES)
                    {
                        int want = (int)Math.Min((long)CHUNK, remaining);
                        byte[] buf = new byte[want];
                        IntPtr got;
                        if (!ReadProcessMemory(h, (IntPtr)((long)baseAddr + off), buf, (IntPtr)want, out got)) break;
                        int n = (int)got.ToInt64();
                        scannedBytes += n;
                        for (int k = 0; k < patterns.Length; k++)
                        {
                            byte[] pb = patBytes[k];
                            for (int i = 0; i + pb.Length <= n; i++)
                            {
                                int j = 0;
                                while (j < pb.Length && buf[i + j] == pb[j]) j++;
                                if (j == pb.Length) hits[k]++;
                            }
                        }
                        off += n;
                        remaining -= n;
                        if (n == 0) break;
                    }
                }
                cursor = baseAddr + (ulong)regionSize;
            }

            sb.AppendLine(string.Format("pid={0} scannedRegions={1} scannedMiB={2:N1} privateExecRegions={3}",
                pid, scannedRegions, scannedBytes / 1048576.0, privateExec));
            sb.Append(execLines.ToString());
            if (privateExec > 0) sb.AppendLine("note: in-memory loader/Bof objects can legitimately create private executable pages; review addresses above.");
            sb.AppendLine("marker hits:");
            bool any = false;
            for (int i = 0; i < patterns.Length; i++)
            {
                if (hits[i] > 0) any = true;
                sb.AppendLine(string.Format("  {0,-28} {1}", patterns[i], hits[i]));
            }
            if (!any) sb.AppendLine("  (no legacy BOF markers found in readable memory)");
            return sb.ToString();
        }
        finally
        {
            CloseHandle(h);
        }
    }
}
"@

[BofMemScan]::Scan($ProcessId, $Patterns)
