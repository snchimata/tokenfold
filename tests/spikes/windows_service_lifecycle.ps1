# Opt-in, disposable runner only. This exercises the actual per-user product task.
param([Parameter(Mandatory)][string]$Cli, [Parameter(Mandatory)][string]$Proxy)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if ($env:TOKENFOLD_WINDOWS_PRODUCT_TEST -cne '1' -or $env:GITHUB_ACTIONS -cne 'true' -or
    $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or $env:RUNNER_OS -cne 'Windows' -or
    [Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {
    throw 'Requires an explicitly enabled GitHub-hosted Windows runner'
}

$local = [Environment]::GetFolderPath('LocalApplicationData')
$manifest = Join-Path $local 'Tokenfold.Service.v1.json'
$lock = [IO.Path]::ChangeExtension($manifest, 'lock')
$dir = Join-Path $local ('TokenfoldLifecycle-' + [guid]::NewGuid().ToString('N'))
$exe = Join-Path $dir 'tokenfold.exe'
$childExe = Join-Path $dir 'tokenfold-proxy.exe'
$config = Join-Path $dir 'probe.toml'
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$name = 'Tokenfold-Proxy-' + $sid
$scheduler = New-Object -ComObject Schedule.Service
$scheduler.Connect()
$folder = $scheduler.GetFolder('\')

function Assert-Absent {
    if (Test-Path -LiteralPath $manifest) { throw 'Service manifest present' }
    try { $null = $folder.GetTask($name) }
    catch [IO.FileNotFoundException] { return }
    throw 'Product task present'
}

function Assert-Closed {
    if (Get-NetTCPConnection -State Listen | Where-Object LocalPort -eq 8787) {
        throw "Port 8787 already has a listener"
    }
}

function Assert-Available {
    Assert-Closed
    $listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 8787)
    try {
        $listener.ExclusiveAddressUse = $true
        $listener.Start()
    } finally { $listener.Stop() }
}

function Show-Registration {
    # Report only comparisons and element names, never paths, SIDs or task arguments.
    try { $task = $folder.GetTask($name) }
    catch [IO.FileNotFoundException] { Write-Host 'Task absent'; return }
    $d = $task.Definition
    Write-Host "Task present; triggers=$($d.Triggers.Count) actions=$($d.Actions.Count)"
    $trigger = $d.Triggers.Item(1)
    $action = $d.Actions.Item(1)
    $sd = [Security.AccessControl.RawSecurityDescriptor]::new($task.GetSecurityDescriptor(5))
    $trustees = @($sid, 'S-1-5-18', 'S-1-5-32-544')
    $aces = foreach ($ace in $sd.DiscretionaryAcl) {
        "$($ace.AceType):$($trustees.IndexOf($ace.SecurityIdentifier.Value))"
    }
    $elements = [regex]::Matches($d.XmlText, '<([a-zA-Z]+)\b') |
        ForEach-Object { $_.Groups[1].Value }
    $id = Get-Generation
    $account = [Security.Principal.WindowsIdentity]::GetCurrent().Name
    $expected = 'O:' + $sid + 'D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;' + $sid + ')'
    Write-Host (@{
        principalName = $d.Principal.UserId -ceq $account
        triggerName = $trigger.UserId -ceq $account
        xmlUsers = @([regex]::Matches($d.XmlText, '<UserId>([^<]+)</UserId>') | ForEach-Object {
            $value = $_.Groups[1].Value
            if ($value -ceq $sid) { 'sid' } elseif ($value -ceq $account) { 'account' }
            elseif ($value -ieq $account) { 'case' } else { 'other' }
        })
        xmlSids = [regex]::Matches($d.XmlText, "<UserId>$sid</UserId>").Count
        descriptor = $d.RegistrationInfo.SecurityDescriptor -ceq $expected
        descriptorOwner = $task.GetSecurityDescriptor(5) -ceq $expected
        state = [int]$task.State; enabled = $task.Enabled; path = $task.Path.Equals('\' + $name)
        ownerIndex = $trustees.IndexOf($sd.Owner.Value); aceIndices = @($aces)
        uri = $d.RegistrationInfo.URI -ceq $task.Path
        principal = $d.Principal.UserId -ceq $sid; trigger = $trigger.UserId -ceq $sid
        context = $d.Actions.Context -ceq 'User'; command = $action.Path -ceq $exe
        directory = $action.WorkingDirectory -ceq $dir
        arguments = $action.Arguments -ceq ('service-supervisor ' + $id)
        elements = @($elements)
    } | ConvertTo-Json -Compress)
}

function Invoke-Product([string]$Operation, [string]$Expected) {
    $params = @('service', $Operation, '--json', '--config', $config)
    if ($Operation -in 'install','ensure') { $params += @('--proxy', $childExe) }
    if ($Operation -eq 'ensure') { $params += '--installed-only' }
    Write-Host "Checking service $Operation (expected: $Expected)"
    $response = & $exe @params
    if ($LASTEXITCODE -ne 0) {
        try { Show-Registration } catch { Write-Host "Registration diagnostic unavailable at line $($_.InvocationInfo.ScriptLineNumber)" }
        throw "Product service $Operation failed"
    }
    $result = $response -join [Environment]::NewLine | ConvertFrom-Json
    if ($result.state -cne $Expected -or $result.enabled -isnot [bool] -or
        $result.enabled -ne ($Expected -cne 'not_installed')) {
        if ($Expected -ceq 'active') {
            $task = $folder.GetTask($name)
            Write-Host "Task state=$($task.State) lastResult=$($task.LastTaskResult)"
        }
        throw "Unexpected product state after $Operation"
    }
}

function Get-Generation {
    $job = [IO.File]::ReadAllText($manifest) | ConvertFrom-Json
    if ($job.cli -cne $exe -or $job.proxy -cne $childExe -or $job.config -cne $config -or
        $job.generation -cnotmatch '\A[0-9a-f]{32}\z' -or $job.hashes.Count -ne 3) {
        throw 'Foreign manifest'
    }
    for ($i = 0; $i -lt 3; $i++) {
        if ($job.hashes[$i] -ne $hashes[$i] -or (Get-FileHash -LiteralPath $files[$i]).Hash -ne $hashes[$i]) {
            throw 'Service inputs changed'
        }
    }
    return $job.generation
}

function Get-OwnedProcess([int]$ProcessId, [string]$ExpectedPath) {
    $item = Get-CimInstance -ClassName Win32_Process -Filter "ProcessId = $ProcessId"
    $owner = Invoke-CimMethod -InputObject $item -MethodName GetOwnerSid
    if ($owner.ReturnValue -ne 0 -or $owner.Sid -cne $sid -or
        $item.ExecutablePath -cne $ExpectedPath -or $null -eq $item.CreationDate) {
        throw 'Process ownership mismatch'
    }
    return $item
}

function Wait-Healthy([Diagnostics.Stopwatch]$Clock, [int]$Seconds) {
    while ($Clock.Elapsed.TotalSeconds -lt $Seconds) {
        Start-Sleep -Milliseconds 200
        $request = [Net.HttpWebRequest]::Create('http://127.0.0.1:8787/health')
        $request.Proxy = $null
        $request.AllowAutoRedirect = $false
        $request.Timeout = 1000
        $request.ReadWriteTimeout = 1000
        try { $response = $request.GetResponse() }
        catch [Net.WebException] {
            if ($_.Exception.Status -ne [Net.WebExceptionStatus]::ConnectFailure) { throw }
            continue
        }
        try {
            if ([int]$response.StatusCode -ne 200) { throw 'Unexpected health status' }
            $health = [IO.StreamReader]::new($response.GetResponseStream()).ReadToEnd() | ConvertFrom-Json
        } finally { $response.Dispose() }
        if ($health.status -cne 'ok' -or $health.service -cne 'tokenfold-proxy' -or $health.pid -le 0) {
            throw 'Health identity mismatch'
        }
        $process = Get-Process -Id $health.pid
        $null = $process.Handle # Retain the actual process object through the crash check.
        $child = Get-OwnedProcess $process.Id $childExe
        $parent = Get-OwnedProcess $child.ParentProcessId $exe
        $sockets = @(Get-NetTCPConnection -State Listen -LocalPort 8787)
        if ($sockets.Count -ne 1 -or $sockets[0].LocalAddress -cne '127.0.0.1' -or
            $sockets[0].OwningProcess -ne $process.Id -or $process.Path -cne $childExe -or
            $parent.CreationDate -gt $child.CreationDate -or
            !$parent.CommandLine.EndsWith(" service-supervisor $generation") -or
            !$child.CommandLine.Contains($config) -or $process.HasExited -or
            $Clock.Elapsed.TotalSeconds -ge $Seconds) {
            throw 'Listener, supervisor or deadline mismatch'
        }
        return @{ Process = $process; Supervisor = $parent.ProcessId; Created = $parent.CreationDate }
    }
    throw 'Health timeout'
}

function Assert-SameSupervisor($A, $B) {
    if ($A.Supervisor -ne $B.Supervisor -or $A.Created -ne $B.Created) {
        throw 'Unexpected supervisor replacement'
    }
}

Assert-Absent
Assert-Available
if (Test-Path -LiteralPath $lock) { throw 'Existing service lock' }
$files = @($exe, $childExe, $config)
$hashes = @((Get-FileHash -LiteralPath $Cli).Hash, (Get-FileHash -LiteralPath $Proxy).Hash)
$generation = $null
$installAttempted = $false
$null = New-Item -ItemType Directory -Path $dir
try {
    [IO.File]::Copy((Get-Item -LiteralPath $Cli).FullName, $exe)
    [IO.File]::Copy((Get-Item -LiteralPath $Proxy).FullName, $childExe)
    [IO.File]::WriteAllText($config, "[proxy]`nupstream = 'https://127.0.0.1:1'`nbind = '127.0.0.1:8787'`n")
    $hashes += (Get-FileHash -LiteralPath $config).Hash
    for ($i = 0; $i -lt 2; $i++) {
        if ((Get-FileHash -LiteralPath $files[$i]).Hash -ne $hashes[$i]) { throw 'Binary copy mismatch' }
    }
    Invoke-Product status not_installed
    $installAttempted = $true
    Invoke-Product install inactive
    $generation = Get-Generation
    $definition = $folder.GetTask($name).Xml
    Invoke-Product status inactive
    Assert-Closed

    Invoke-Product start active
    $first = Wait-Healthy ([Diagnostics.Stopwatch]::StartNew()) 30
    Invoke-Product ensure active
    Invoke-Product ensure active
    $same = Wait-Healthy ([Diagnostics.Stopwatch]::StartNew()) 30
    Assert-SameSupervisor $first $same
    if ($first.Process.HasExited -or $same.Process.Id -ne $first.Process.Id) { throw 'Ensure replaced proxy' }

    foreach ($cycle in 1..3) {
        $restart = [Diagnostics.Stopwatch]::StartNew()
        Invoke-Product restart active
        if (!$first.Process.WaitForExit(5000)) { throw 'Original proxy survived restart' }
        Invoke-Product status active
        $next = Wait-Healthy $restart 90
        $restart.Stop()
        if ($first.Process.Id -eq $next.Process.Id -or $first.Supervisor -eq $next.Supervisor -or
            (Get-Generation) -cne $generation -or !$folder.GetTask($name).Xml.Equals($definition) -or
            $next.Process.HasExited) { throw 'Refusing crash of unverified proxy' }
        Write-Host "Restart $cycle verified in $($restart.ElapsedMilliseconds) ms"
        $first = $next
    }

    $clock = [Diagnostics.Stopwatch]::StartNew()
    $next.Process.Kill()
    if (!$next.Process.WaitForExit(5000)) { throw 'Proxy did not exit' }
    $recovered = Wait-Healthy $clock 90
    Assert-SameSupervisor $next $recovered
    $elapsed = $clock.ElapsedMilliseconds
    if ($recovered.Process.Id -eq $next.Process.Id -or $elapsed -ge 90000) { throw 'Recovery failed' }
    Invoke-Product status active
    Invoke-Product stop inactive
    if (!$recovered.Process.WaitForExit(5000)) { throw 'Proxy survived stop' }
    Assert-Closed
    Invoke-Product status inactive
    if ((Get-Generation) -cne $generation) { throw 'Generation changed' }
    Invoke-Product uninstall not_installed
    Assert-Absent
    Invoke-Product status not_installed
} finally {
    if ($installAttempted -and (Test-Path -LiteralPath $manifest)) {
        $current = Get-Generation
        if ($generation -and $current -cne $generation) { throw 'Refusing foreign cleanup' }
        Invoke-Product uninstall not_installed
    }
    Assert-Absent
    Assert-Closed
    if ((Get-Item -LiteralPath $dir).Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "Refusing redirected cleanup"
    }
    for ($i = 0; $i -lt $files.Count; $i++) {
        $file = $files[$i]
        if (!(Test-Path -LiteralPath $file)) { continue }
        if (((Get-Item -LiteralPath $file).Attributes -band [IO.FileAttributes]::ReparsePoint) -or
            (Get-FileHash -LiteralPath $file).Hash -ne $hashes[$i]) {
            throw "Refusing cleanup of changed file"
        }
        Remove-Item -LiteralPath $file
    }
    [IO.Directory]::Delete($dir)
}
Write-Output "Product service lifecycle passed; restart in $($restart.ElapsedMilliseconds) ms; supervised recovery in $elapsed ms"
