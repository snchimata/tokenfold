# Static -Command payload. Never interpolate the environment into executable text.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Assert-ActionPath {
    # The scheduler executes the CLI before it can verify its own digest.
    $trusted = @($sid, 'S-1-5-18', 'S-1-5-32-544',
        'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464') # TrustedInstaller
    $write = [Security.AccessControl.FileSystemRights]'Write,Delete,DeleteSubdirectoriesAndFiles,ChangePermissions,TakeOwnership'
    $item = [IO.FileInfo]::new($cli)
    $dir = $item.Directory
    while ($null -ne $item) {
        if (!$item.Exists -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw }
        $acl = $item.GetAccessControl()
        $sd = [Security.AccessControl.RawSecurityDescriptor]::new($acl.GetSecurityDescriptorBinaryForm(), 0)
        if ($sd.Owner.Value -cnotin $trusted -or !$sd.DiscretionaryAcl.Count) { throw }
        foreach ($ace in $sd.DiscretionaryAcl) {
            if ([int]$ace.AceFlags -band [int][Security.AccessControl.AceFlags]::InheritOnly) { continue }
            if ($ace.AceType -eq [Security.AccessControl.AceType]::AccessDenied) { continue }
            if ($ace.AceType -ne [Security.AccessControl.AceType]::AccessAllowed) { throw }
            if ($ace.SecurityIdentifier.Value -cnotin $trusted -and ($ace.AccessMask -band [int]$write)) { throw }
        }
        if ($item.FullName -ieq $env:TF_ANCHOR) { return }
        $item = $dir
        if ($null -ne $dir) { $dir = $dir.Parent }
    }
    throw
}

function Assert-Owner($task) {
    # OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION. No third-party grants.
    $sd = [Security.AccessControl.RawSecurityDescriptor]::new($task.GetSecurityDescriptor(5))
    if ($sd.Owner.Value -cne $sid -or !$sd.DiscretionaryAcl.Count) { throw }
    $granted = $false
    foreach ($ace in $sd.DiscretionaryAcl) {
        if ($ace.AceType -ne [Security.AccessControl.AceType]::AccessAllowed -or
            $ace.SecurityIdentifier.Value -cnotin @($sid, 'S-1-5-18', 'S-1-5-32-544')) { throw }
        if ($ace.SecurityIdentifier.Value -ceq $sid) { $granted = $true }
    }
    if (!$granted) { throw }
}

function Read-Snapshot {
    try { $task = $folder.GetTask($name) }
    catch [IO.FileNotFoundException] { return @{ State = 'absent' } }
    if (!$generation -or !$task.Enabled -or !$task.Path.Equals($path)) { throw }
    Assert-Owner $task
    # Compare full COM serialization ordinally, including every trigger, setting,
    # action and argument. Unknown scheduler rewrites are not proof of ownership.
    if (!$task.Definition.XmlText.Equals($expected)) { throw }
    $state = switch ($task.State) {
        3 { 'idle' }
        4 { 'running' }
        default { throw }
    }
    return @{ State = $state; Task = $task }
}

function Confirm-State($target, $previous) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        $current = (Read-Snapshot).State
        if ($current -ceq $target) {
            # Stopping the scheduled supervisor closes a pipe. Its proxy can still be draining.
            if ($op -cne 'stop') { return $target }
            $endpoint = [Net.IPEndPoint]::new([Net.IPAddress]::Loopback, 8787)
            $network = [Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties()
            if ($network.GetActiveTcpListeners() -notcontains $endpoint) { return $target }
        } elseif ($current -cne $previous) { throw }
        [Threading.Thread]::Sleep(100)
    } while ($timer.ElapsedMilliseconds -lt 4000)
    throw
}

try {
    $op = $env:TF_OPERATION
    $cli = $env:TF_CLI
    $generation = $env:TF_ID
    if ($op -cnotin 'inspect','create','start','stop','delete','validate' -or
        ($generation -cnotmatch '\A[0-9a-f]{32}\z' -and ($generation -or $op -cne 'inspect')) -or
        $cli -notmatch '\A[A-Za-z]:\\[^%"\x00-\x1f]+\.exe\z' -or
        !$cli.Equals([IO.Path]::GetFullPath($cli))) { throw }
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $sid = $identity.User.Value
    if ($op -cin 'validate','create','start') { Assert-ActionPath }
    $name = 'Tokenfold-Proxy-' + $sid
    $path = '\' + $name
    $security = 'O:' + $sid + 'D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;' + $sid + ')'
    # Avoid loading the Utility module in the isolated shell.
    $scheduler = [Activator]::CreateInstance([Type]::GetTypeFromProgID('Schedule.Service', $true))
    $scheduler.Connect()
    $folder = $scheduler.GetFolder('\')
    # Without a manifest only absence is acceptable. No definition to compare.
    if (!$generation) {
        [Console]::Out.WriteLine((Read-Snapshot).State)
        exit 0
    }
    $def = $scheduler.NewTask(0)
    $def.RegistrationInfo.URI = $path
    # Registration persists its SDDL in the XML checked by every subsequent operation.
    $def.RegistrationInfo.SecurityDescriptor = $security
    $def.Principal.Id = 'User'
    $def.Principal.UserId = $sid
    $def.Principal.LogonType = 3 # TASK_LOGON_INTERACTIVE_TOKEN
    $def.Principal.RunLevel = 0
    $def.Settings.ExecutionTimeLimit = 'PT0S'
    $def.Settings.MultipleInstances = 2 # TASK_INSTANCES_IGNORE_NEW
    $def.Settings.DisallowStartIfOnBatteries = $false
    $def.Settings.StopIfGoingOnBatteries = $false
    $trigger = $def.Triggers.Create(9) # TASK_TRIGGER_LOGON
    # Scheduler serializes the logon trigger as the current account, not its SID.
    $trigger.UserId = $identity.Name
    $def.Actions.Context = 'User'
    $action = $def.Actions.Create(0) # TASK_ACTION_EXEC
    $action.Path = $cli
    $action.WorkingDirectory = [IO.Path]::GetDirectoryName($cli)
    $action.Arguments = 'service-supervisor ' + $generation
    $expected = $def.XmlText
    # Keep registration bound to the SID, even if the account is renamed.
    $trigger.UserId = $sid

    if ($op -cin 'validate','create') {
        # TASK_VALIDATE_ONLY, never combined with a registration flag.
        $null = $folder.RegisterTaskDefinition($name, $def, 1, $sid, $null, 3, $security)
    }
    $before = Read-Snapshot
    $result = switch ($op) {
        'inspect' { $before.State }
        'validate' { $before.State }
        'create' {
            if ($before.State -cne 'absent') { throw }
            # TASK_CREATE | TASK_DONT_ADD_PRINCIPAL_ACE. Never update or replace.
            $null = $folder.RegisterTaskDefinition($name, $def, 18, $sid, $null, 3, $security)
            Confirm-State 'idle' 'absent'
        }
        'start' {
            if ($before.State -ceq 'idle') { $null = $before.Task.Run($null) }
            elseif ($before.State -cne 'running') { throw }
            Confirm-State 'running' 'idle'
        }
        'stop' {
            if ($before.State -ceq 'running') { $null = $before.Task.Stop(0) }
            elseif ($before.State -cne 'idle') { throw }
            Confirm-State 'idle' 'running'
        }
        'delete' {
            if ($before.State -cne 'idle') { throw }
            $null = $folder.DeleteTask($name, 0)
            Confirm-State 'absent' 'idle'
        }
    }
    [Console]::Out.WriteLine($result)
} catch {
    # Failed rechecks are ambiguous. Don't attempt rollback or expose diagnostics.
    exit 1
}
