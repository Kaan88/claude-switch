param([Parameter(Mandatory)] [string] $Helper)
$ErrorActionPreference = 'Stop'
$hosted = $env:GITHUB_ACTIONS -eq 'true' -and $env:RUNNER_ENVIRONMENT -eq 'github-hosted' -and (Test-Path C:\hostedtoolcache\windows)
$vm = (Get-ItemProperty 'HKLM:\HARDWARE\DESCRIPTION\System\BIOS').SystemManufacturer -eq 'VMware, Inc.' -and
    (Test-Path C:\claude-switch-sandbox-test-machine.txt) -and $env:USERNAME -eq 'csTestAdmin'
if (-not ($hosted -or $vm)) { throw 'Disposable machines only' }
$env:CLAUDE_SWITCH_SANDBOX_TESTS = 'this-machine-can-be-thrown-away'
$results = 'C:\cs-check\results'
$project = 'C:\cs-check\project'
[void][IO.Directory]::CreateDirectory($results)
[void][IO.Directory]::CreateDirectory($project)
function Write-TrialLog([string] $Message) {
    "$(Get-Date -Format o) $Message" | Tee-Object -FilePath "$results\trial.txt" -Append
}
function Invoke-Trial([string[]] $Arguments, [int] $Seconds) {
    $child = Start-Process -FilePath $Helper -ArgumentList $Arguments -PassThru -NoNewWindow -RedirectStandardOutput "$results\out.txt" -RedirectStandardError "$results\err.txt"
    try {
        if (!$child.WaitForExit($Seconds * 1000)) {
            $child.Kill()
            throw "timeout after $Seconds seconds"
        }
        $child.WaitForExit()
        if ($child.ExitCode -ne 0) {
            throw "exit $($child.ExitCode) $(Get-Content "$results\err.txt" -Raw)"
        }
    } finally { $child.Dispose() }
}
Write-TrialLog "Windows $([Environment]::OSVersion.Version) $((Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion').UBR)"
Add-Type -TypeDefinition @'
using System;
using System.Net;
using System.Net.Sockets;
using System.Threading;
public static class LoopbackLoad {
    static volatile bool stopping;
    static Thread[] threads = new Thread[8];
    static int[] counts = new int[threads.Length];
    public static volatile string error;
    static void Run(object index) {
        int i = (int)index;
        try {
            while (!stopping) {
                using (var udp = new UdpClient(new IPEndPoint(IPAddress.Loopback,0)))
                using (var tcp = new Socket(AddressFamily.InterNetwork,SocketType.Stream,ProtocolType.Tcp)) {
                    tcp.Bind(new IPEndPoint(IPAddress.Loopback,0));
                    Interlocked.Increment(ref counts[i]);
                }
                Thread.Sleep(50);
            }
        } catch(Exception e) { error = e.Message; }
    }
    public static void Start() {
        for (int i=0; i<threads.Length; i++) {
            threads[i]=new Thread(Run);
            threads[i].IsBackground=true;
            threads[i].Start(i);
        }
    }
    public static int[] Counts() { return (int[])counts.Clone(); }
    public static void Stop() {
        stopping=true;
        foreach (var thread in threads) if (!thread.Join(3000)) throw new TimeoutException();
    }
}
'@
function Invoke-OfflineCommand {
    Invoke-Trial @('exec','trial','offline',$project,'cmd.exe','/d','/c','echo','completed') 20
    if ((Get-Content "$results\out.txt" -Raw).Trim() -ne 'completed') { throw 'No command output' }
}
try {
    Write-TrialLog 'Starting setup with one trial per account'
    Invoke-Trial @('set-up','trial') 160
    Invoke-OfflineCommand
    Write-TrialLog 'Single command passed. Starting parallel binds.'
    [LoopbackLoad]::Start()
    try {
        $clock = [Diagnostics.Stopwatch]::StartNew()
        $previous = [LoopbackLoad]::Counts()
        $n = 0
        do {
            Invoke-OfflineCommand
            $n++
            Start-Sleep -Milliseconds 750
            if ([LoopbackLoad]::error) { throw [LoopbackLoad]::error }
            $counts = [LoopbackLoad]::Counts()
            for ($i = 0; $i -lt $counts.Length; $i++) {
                if ($counts[$i] -le $previous[$i]) { throw "No progress from worker $i" }
            }
            $previous = $counts
            if ($n % 15 -eq 0) { Write-TrialLog "$($clock.Elapsed) commands=$n TCP+UDP pairs per worker=$counts" }
        } while ($clock.Elapsed.TotalMinutes -lt 30)
    } finally { [LoopbackLoad]::Stop() }
    Write-TrialLog "Stress passed $($clock.Elapsed) commands=$n TCP+UDP pairs per worker=$counts"
} catch {
    Write-TrialLog "Failed $_"
    throw
} finally {
    Write-TrialLog 'Removing trial setup'
    Invoke-Trial @('remove','trial') 100
    Write-TrialLog 'Removal returned zero'
}
