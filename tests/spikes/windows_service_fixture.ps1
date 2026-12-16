# Disposable Windows runner probe, not a persistent service installer.
param([Parameter(Mandatory)][string]$Proxy, [Parameter(Mandatory)][string]$Supervisor, [switch]$ValidateOnly)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if (!$ValidateOnly -and !($env:GITHUB_ACTIONS -eq 'true' -and
        $env:RUNNER_ENVIRONMENT -eq 'github-hosted' -and
        $env:TOKENFOLD_WINDOWS_SERVICE_FIXTURE -eq '1')) {
    throw 'Lifecycle requires an explicitly enabled disposable GitHub runner'
}

$source = (Get-Item -LiteralPath $Proxy).FullName
$supervisorSource = (Get-Item -LiteralPath $Supervisor).FullName
$name = 'TokenfoldProbe-' + [guid]::NewGuid().ToString('N')
$dir = Join-Path ([IO.Path]::GetTempPath()) $name
$exe = Join-Path $dir 'tokenfold-proxy.exe'
$supervisorExe = Join-Path $dir 'tokenfold-supervisor.exe'
$config = Join-Path $dir 'fixture.toml'
$listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
try {
    $listener.Start()
    $port = $listener.LocalEndpoint.Port
} finally {
    $listener.Stop()
}

$scheduler = New-Object -ComObject Schedule.Service
$scheduler.Connect()
$folder = $scheduler.GetFolder('\')
$definition = $scheduler.NewTask(0)
$user = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$definition.Principal.UserId = $user
$definition.Principal.LogonType = 3  # Interactive token, no password.
$definition.Principal.RunLevel = 0
$definition.Settings.ExecutionTimeLimit = 'PT3M'
# Start once. Only the bounded supervisor may restart the proxy.
$null = $definition.Triggers.Create(7)  # TASK_TRIGGER_REGISTRATION
$action = $definition.Actions.Create(0)
$action.Path = $supervisorExe
$action.WorkingDirectory = $dir
$action.Arguments = [string]$port
function Get-OwnedProcess([int]$ProcessId) {
    $instance = Get-CimInstance -ClassName Win32_Process -Filter "ProcessId = $ProcessId"
    $owner = Invoke-CimMethod -InputObject $instance -MethodName GetOwnerSid
    if ($owner.ReturnValue -ne 0 -or $owner.Sid -ne $user) {
        throw 'Process owner does not match the task principal'
    }
    return $instance
}

function Assert-TaskAbsent {
    try { $null = $folder.GetTask($name) }
    catch [IO.FileNotFoundException] { return }
    throw 'Probe task unexpectedly registered'
}

# TASK_VALIDATE_ONLY is mutually exclusive with registration.
$null = $folder.RegisterTaskDefinition($name, $definition, 1, $user, $null, 3)
Assert-TaskAbsent
if ($ValidateOnly) {
    $null = Get-OwnedProcess $PID
    Write-Output 'Task Scheduler validated the action and settings without registration'
    return
}

function Wait-Proxy([Diagnostics.Stopwatch]$Clock, [int]$Limit, [string]$Phase) {
    $lastStatus = 'no attempt'
    while ($Clock.Elapsed.TotalSeconds -lt $Limit) {
        Start-Sleep -Milliseconds 250
        $request = [Net.HttpWebRequest]::Create("http://127.0.0.1:$port/health")
        $request.Proxy = $null
        $request.AllowAutoRedirect = $false
        $request.Timeout = 1000
        $request.ReadWriteTimeout = 1000
        # A health connection must not survive the deliberate proxy kill.
        $request.KeepAlive = $false
        try {
            $response = $request.GetResponse()
            try {
                $body = [IO.StreamReader]::new($response.GetResponseStream()).ReadToEnd()
            } finally { $response.Dispose() }
        }
        catch [Net.WebException] {
            $lastStatus = $_.Exception.Status
            if ($null -ne $_.Exception.Response) {
                $lastStatus = $_.Exception.Response.StatusCode
                $_.Exception.Response.Dispose()
            }
            continue
        }
        $health = $body | ConvertFrom-Json
        $process = Get-Process -Id $health.pid
        $null = $process.Handle  # Retain the verified process, not just a reusable PID.
        $child = Get-OwnedProcess $process.Id
        $parent = Get-OwnedProcess $child.ParentProcessId
        if ($parent.ExecutablePath -ne $supervisorExe -or $null -eq $parent.CreationDate -or
                $null -eq $child.CreationDate -or $parent.CreationDate -gt $child.CreationDate) {
            throw 'Proxy parent does not match the scheduled supervisor'
        }
        $socket = Get-NetTCPConnection -State Listen -LocalPort $port -LocalAddress 127.0.0.1
        if ($health.status -ne 'ok' -or $health.service -ne 'tokenfold-proxy' -or
                $process.Path -ne $exe -or $process.Id -ne $socket.OwningProcess -or
                $Clock.Elapsed.TotalSeconds -ge $Limit) {
            throw 'Listener identity or startup time failed verification'
        }
        return @{ Proxy = $process; ParentId = $parent.ProcessId; ParentStart = $parent.CreationDate }
    }
    $snapshot = $folder.GetTask($name)
    throw ('Scheduled proxy {0} timed out after {1} ms: task state={2}, last result=0x{3:X8}, health={4}' -f
        $Phase, $Clock.ElapsedMilliseconds, $snapshot.State, $snapshot.LastTaskResult, $lastStatus)
}

$null = New-Item -ItemType Directory -Path $dir
$task = $null
$registered = $null
try {
    Copy-Item -LiteralPath $source -Destination $exe
    Copy-Item -LiteralPath $supervisorSource -Destination $supervisorExe
    [IO.File]::WriteAllText($config, '')
    # TASK_CREATE only: never update an existing definition. No logon trigger.
    $task = $folder.RegisterTaskDefinition($name, $definition, 2, $user, $null, 3)
    $registered = $task.Xml
    $first = Wait-Proxy ([Diagnostics.Stopwatch]::StartNew()) 30 'initial start'
    Write-Host 'Initial scheduled proxy passed identity and health checks'
    if ($folder.GetTask($name).Xml -cne $registered) { throw 'Refusing to kill a changed task child' }
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $first.Proxy.Kill()
    if (!$first.Proxy.WaitForExit(5000)) { throw 'Original process did not exit' }
    Write-Host 'Original proxy exited; waiting for supervised recovery'
    $next = Wait-Proxy $clock 90 'automatic restart'
    $elapsed = $clock.ElapsedMilliseconds
    if ($next.Proxy.Id -eq $first.Proxy.Id -or $elapsed -ge 90000 -or
            $next.ParentId -ne $first.ParentId -or $next.ParentStart -ne $first.ParentStart) {
        throw 'Automatic restart under the same supervisor failed'
    }
} finally {
    if ($null -ne $task) {
        $current = $folder.GetTask($name)
        if ($current.Xml -cne $registered) { throw 'Refusing cleanup of a changed definition' }
        if ($current.State -in 2, 4) { $current.Stop(0) }
        $folder.DeleteTask($name, 0)
        Assert-TaskAbsent
        if ($null -ne (Get-Process tokenfold-proxy,tokenfold-supervisor -ErrorAction SilentlyContinue |
                Where-Object { $_.Path -in @($exe, $supervisorExe) } | Where-Object { !$_.WaitForExit(5000) })) {
            throw 'Fixture process remains after task removal'
        }
    }
    Remove-Item -LiteralPath $exe, $supervisorExe, $config -Force -ErrorAction SilentlyContinue
    [IO.Directory]::Delete($dir)
}
Write-Output "Scheduled proxy recovered in $elapsed ms; task and fixture removed"
