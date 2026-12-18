# Install in the signed-in SSH user's desktop session, at that user's privilege.
param(
    [Parameter(Mandatory=$true)][string]$Candidate,
    [Parameter(Mandatory=$true)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$Sha256
)
$ErrorActionPreference = 'Stop'
$root = Join-Path $env:USERPROFILE '.devcoordinator2'
[void][System.IO.Directory]::CreateDirectory($root)
$worker = Join-Path $root 'worker.exe'
foreach ($item in @($root, $worker)) {
    if ((Test-Path -LiteralPath $item) -and ((Get-Item -Force -LiteralPath $item).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Worker installation paths must be local and must not be links.'
    }
}
$name = 'DevCoordinator2Worker'
$description = 'DevCoordinator2 destination scheduler'
$user = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$task = Get-ScheduledTask -TaskName $name -TaskPath '\' -ErrorAction SilentlyContinue
if ($task) {
    if ($task.Description -ne $description -or $task.Actions[0].Execute -ne $worker) {
        throw 'Unmanaged scheduled task already exists.'
    }
    if ($task.State -eq 'Running') {
        if ((Get-FileHash -LiteralPath $worker -Algorithm SHA256).Hash -eq $Sha256) {
            & $worker --version
            exit $LASTEXITCODE
        }
        throw 'Pause incoming work, drain the queue and stop the old resident before upgrading.'
    }
}
$staged = Join-Path $root ('worker-' + [guid]::NewGuid().ToString('N') + '.exe')
try {
    Copy-Item -LiteralPath $Candidate -Destination $staged
    if ((Get-FileHash -LiteralPath $staged -Algorithm SHA256).Hash -ne $Sha256) { throw 'Worker checksum mismatch.' }
    $version = & $staged --version
    if ($LASTEXITCODE -ne 0 -or $version -notmatch '^devcoordinator2-worker ') { throw 'Invalid worker.' }
    if (Test-Path -LiteralPath $worker) {
        if (-not $task) { throw 'Unmanaged executable already exists.' }
        [System.IO.File]::Replace($staged, $worker, "$worker.previous")
    } else {
        Move-Item -LiteralPath $staged -Destination $worker
    }
    $action = New-ScheduledTaskAction -Execute $worker -Argument 'serve' -WorkingDirectory $env:USERPROFILE
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $user
    $principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited
    $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable
    Register-ScheduledTask -TaskName $name -Action $action -Trigger $trigger -Settings $settings -Description $description -Principal $principal -Force | Out-Null
    Start-ScheduledTask -TaskName $name
    $version
} finally {
    if (Test-Path -LiteralPath $staged) { Remove-Item -LiteralPath $staged }
}
