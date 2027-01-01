# Runs a two-copy test under peerparty: run_pair.ps1 <test.py> [-Env NAME=VALUE,...]
# [-RoleEnv A:NAME=VALUE,...] [-Roles A[,B]] [-PeerParty exe] [-Game key] [-Work dir] [-Direct]
# Each copy is `peerparty --multi-instance python <test.py> A|B`. With -Direct, each role
# is `python <test.py> A` alone, and PPTEST_PEERPARTY names the exe: the test starts
# peerparty itself (a split-screen session is one peerparty for all of its copies).
# Prints both outputs and the peerparty log lines that matter. Work files stay in
# $env:PPTEST_DIR. -RoleEnv values are set for that copy only. -Game is PEERPARTY_GAME,
# so parallel pairs don't meet. Both copies are started together; the test waits until
# the other shows up.
param(
    [string]$Test,
    [string[]]$Env = @(),
    [string[]]$RoleEnv = @(),
    [string[]]$Roles = @('A', 'B'),
    [string]$PeerParty = '',
    [string]$Game = '',
    [string]$Work = '',
    [switch]$Direct
)
$ErrorActionPreference = 'Stop'
$pp = if ($PeerParty) { $PeerParty } elseif ($env:CARGO_TARGET_DIR) { Join-Path $env:CARGO_TARGET_DIR 'testexe\peerparty.exe' } else { "$env:TEMP\cargo-target\peerparty\testexe\peerparty.exe" }
$dir = if ($Work) { $Work } else { Join-Path $env:TEMP ("ppwork\run-" + [IO.Path]::GetFileNameWithoutExtension($Test)) }
Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
New-Item -ItemType Directory $dir | Out-Null
$env:PPTEST_DIR = $dir
# Loopback only: no Windows Firewall prompt for python.exe.
$env:PEERPARTY_LOOPBACK = '1'
# Never public sessions, whatever the launcher's saved settings say (a test's -Env can
# still turn them on).
$env:PEERPARTY_PUBLIC = '0'
if ($Game) { $env:PEERPARTY_GAME = $Game }
foreach ($kv in $Env) { $k, $v = $kv -split '=', 2; Set-Item "env:$k" $v }
# PPTEST_PYTHON: another interpreter, such as a 32-bit one for a 32-bit DLL.
$py = if ($env:PPTEST_PYTHON) { $env:PPTEST_PYTHON } else { (Get-Command python).Source }
# pythonw beside it: peerparty.exe has no console here (its stderr is redirected), so a
# console python would open a window of its own on screen. The tests write their own
# logs; nothing reads python's output.
$pyw = Join-Path (Split-Path $py) 'pythonw.exe'
if (Test-Path -LiteralPath $pyw) { $py = $pyw }
# Track the entire process tree (including grandchildren that outlive their parent, such
# as a starter's game) with a Win32 Job Object configured with KILL_ON_JOB_CLOSE so
# teardown atomically kills any remaining descendants with zero WMI polling overhead.
if (-not ([System.Management.Automation.PSTypeName]'PeerPartyTest.JobObject').Type) {
    try {
        Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

namespace PeerPartyTest
{
    public static class JobObject
    {
        private const int JobObjectExtendedLimitInformation = 9;
        private const uint JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE = 0x2000;

        [StructLayout(LayoutKind.Sequential)]
        public struct IO_COUNTERS
        {
            public ulong ReadOperationCount;
            public ulong WriteOperationCount;
            public ulong OtherOperationCount;
            public ulong ReadTransferCount;
            public ulong WriteTransferCount;
            public ulong OtherTransferCount;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct JOBOBJECT_BASIC_LIMIT_INFORMATION
        {
            public long PerProcessUserTimeLimit;
            public long PerJobUserTimeLimit;
            public uint LimitFlags;
            public UIntPtr MinimumWorkingSetSize;
            public UIntPtr MaximumWorkingSetSize;
            public uint ActiveProcessLimit;
            public UIntPtr Affinity;
            public uint PriorityClass;
            public uint SchedulingClass;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct JOBOBJECT_EXTENDED_LIMIT_INFORMATION
        {
            public JOBOBJECT_BASIC_LIMIT_INFORMATION BasicLimitInformation;
            public IO_COUNTERS IoInfo;
            public UIntPtr ProcessMemoryLimit;
            public UIntPtr JobMemoryLimit;
            public UIntPtr PeakProcessMemoryUsed;
            public UIntPtr PeakJobMemoryUsed;
        }

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern IntPtr CreateJobObjectW(IntPtr lpJobAttributes, string lpName);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool SetInformationJobObject(
            IntPtr hJob,
            int jobObjectInfoClass,
            ref JOBOBJECT_EXTENDED_LIMIT_INFORMATION lpJobObjectInfo,
            uint cbJobObjectInfoLength);

        [DllImport("kernel32.dll", SetLastError = true)]
        public static extern bool AssignProcessToJobObject(IntPtr hJob, IntPtr hProcess);

        [DllImport("kernel32.dll", SetLastError = true)]
        public static extern bool CloseHandle(IntPtr hObject);

        public static IntPtr CreateKillOnCloseJob()
        {
            IntPtr job = CreateJobObjectW(IntPtr.Zero, null);
            if (job == IntPtr.Zero) return IntPtr.Zero;
            var info = new JOBOBJECT_EXTENDED_LIMIT_INFORMATION();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            uint size = (uint)Marshal.SizeOf(typeof(JOBOBJECT_EXTENDED_LIMIT_INFORMATION));
            if (!SetInformationJobObject(job, JobObjectExtendedLimitInformation, ref info, size))
            {
                CloseHandle(job);
                return IntPtr.Zero;
            }
            return job;
        }
    }
}
'@
    }
    catch {
        if (-not ([System.Management.Automation.PSTypeName]'PeerPartyTest.JobObject').Type) { throw }
    }
}
$srcDir = Split-Path -Parent $Test
# Stage Python test scripts into $Work (%TEMP%) so Player 2's save isolation never hides
# them when the checkout itself lives under Documents.
$stageDir = Join-Path $dir 'scripts'
New-Item -ItemType Directory -Force -Path $stageDir | Out-Null
Copy-Item -Path (Join-Path $srcDir '*.py') -Destination $stageDir -Force
$runTest = Join-Path $stageDir (Split-Path -Leaf $Test)
if ((Split-Path -Leaf $Test) -eq 'galaxy_test.py') {
    $galaxySrc = Join-Path (Split-Path -Parent (Split-Path -Parent $srcDir)) 'crates\hooks\hook_galaxy\src\galaxy'
    if (Test-Path -LiteralPath (Join-Path $galaxySrc 'vt.rs')) {
        $galaxyStage = Join-Path $stageDir 'galaxy_vt'
        New-Item -ItemType Directory -Force -Path (Join-Path $galaxyStage 'vt') | Out-Null
        Copy-Item -LiteralPath (Join-Path $galaxySrc 'vt.rs') -Destination $galaxyStage -Force
        Copy-Item -Path (Join-Path $galaxySrc 'vt\*.rs') -Destination (Join-Path $galaxyStage 'vt') -Force
        $env:PPTEST_GALAXY_VT_DIR = $galaxyStage
    }
}
$job = [PeerPartyTest.JobObject]::CreateKillOnCloseJob()
$unassigned = @()
$procs = @()
try {
    $procs = @(foreach ($role in $Roles) {
        $mine = foreach ($re in $RoleEnv) { $r, $kv = $re -split ':', 2; if ($r -eq $role) { $kv } }
        $savedEnv = @{}
        try {
            foreach ($kv in $mine) {
                $k, $v = $kv -split '=', 2
                if (-not $savedEnv.ContainsKey($k)) {
                    $prev = Get-Item "env:$k" -ErrorAction SilentlyContinue
                    $savedEnv[$k] = if ($null -ne $prev) { $prev.Value } else { $null }
                }
                Set-Item "env:$k" $v
            }
            $p = if ($Direct) {
                # The role starts peerparty (one session for every copy), so it needs the exe.
                if (-not $savedEnv.ContainsKey('PPTEST_PEERPARTY')) {
                    $prev = Get-Item 'env:PPTEST_PEERPARTY' -ErrorAction SilentlyContinue
                    $savedEnv['PPTEST_PEERPARTY'] = if ($null -ne $prev) { $prev.Value } else { $null }
                }
                $env:PPTEST_PEERPARTY = $pp
                Start-Process -FilePath $py -ArgumentList @("`"$runTest`"", $role) `
                    -RedirectStandardError "$dir\$role.err" -PassThru -NoNewWindow -WorkingDirectory $stageDir
            }
            else {
                Start-Process -FilePath $pp -ArgumentList @('--multi-instance', '--log-dir', "`"$dir\logs`"", "`"$py`"", "`"$runTest`"", $role) `
                    -RedirectStandardError "$dir\$role.err" -PassThru -NoNewWindow -WorkingDirectory $stageDir
            }
            if ($job -ne [IntPtr]::Zero -and -not $p.HasExited) {
                if (-not [PeerPartyTest.JobObject]::AssignProcessToJobObject($job, $p.Handle)) {
                    $unassigned += $p
                }
            }
            elseif ($job -eq [IntPtr]::Zero) {
                $unassigned += $p
            }
            $p
        }
        finally {
            foreach ($k in $savedEnv.Keys) {
                if ($null -eq $savedEnv[$k]) {
                    Remove-Item "env:$k" -ErrorAction SilentlyContinue
                }
                else {
                    Set-Item "env:$k" $savedEnv[$k]
                }
            }
        }
    })
    $deadline = (Get-Date).AddSeconds(120)
    foreach ($p in $procs) {
        if (-not $p.HasExited) {
            $remainingMs = [int][Math]::Max(0, ($deadline - (Get-Date)).TotalMilliseconds)
            if ($remainingMs -gt 0) {
                [void]$p.WaitForExit($remainingMs)
            }
        }
    }
}
finally {
    # A copy that hung (a build that stops on a dialog, say) mustn't outlive its test, nor
    # anything it started. Closing the job handle terminates every process in the job.
    if ($job -ne [IntPtr]::Zero) {
        [void][PeerPartyTest.JobObject]::CloseHandle($job)
        $job = [IntPtr]::Zero
    }
    $unassigned | Where-Object { -not $_.HasExited } | ForEach-Object { & taskkill.exe /PID $_.Id /T /F 2>&1 | Out-Null }
}
foreach ($role in $Roles) { "---- $role (exit $((Get-Content "$dir\$role.result" -ErrorAction SilentlyContinue)))"; Get-Content "$dir\$role.log" -ErrorAction SilentlyContinue }
