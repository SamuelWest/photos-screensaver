# Creates, shows, updates and deletes the scheduled task that runs scan.py, and pauses or resumes its scan.
param([Parameter(Mandatory)][ValidateSet('create', 'show', 'delete', 'pause', 'resume')][string]$Action)
$ErrorActionPreference = 'Stop'
$name = 'Facet photo scan'
$local = Join-Path $PSScriptRoot 'local'
$paused = Join-Path $local 'paused'
New-Item -ItemType Directory -Force $local | Out-Null

function Stop-Scan {
    # Ends scan.py and everything it started, but no other program that has its number by now.
    $file = Join-Path $local 'scan.pid'
    if (-not (Test-Path $file)) { return }
    $process = Get-CimInstance Win32_Process -Filter "ProcessId = $(Get-Content $file)"
    if ($process.CommandLine -like '*scan.py*') { taskkill /T /F /PID $process.ProcessId | Out-Null }
    Remove-Item $file
}

function Show-Scan {
    $task = Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue
    if (-not $task) { 'There is no scheduled task.'; return }
    "Scheduled task: $($task.State)"
    if (Test-Path $paused) { 'Paused. It resumes by itself 6 hours after the pause.' }
    foreach ($log in 'scan-jobs.log', 'export.log') {
        $file = Join-Path $local $log
        if (Test-Path $file) { ''; "${log}:"; Get-Content $file -Tail 5 -Encoding utf8 }
    }
    $progress = Join-Path $local 'scan.log'
    if (Test-Path $progress) {
        $last = Get-Content $progress -Tail 40 -Encoding utf8 | Select-String '"current": (\d+), "total": (\d+)' | Select-Object -Last 1
        if ($last) { ''; "Photos in the current or last job: $($last.Matches[0].Groups[1].Value) of $($last.Matches[0].Groups[2].Value)" }
    }
}

switch ($Action) {
    'create' {
        $settings = Join-Path $PSScriptRoot '.env'
        if (-not (Test-Path $settings)) { throw 'Fill in the Facet folder in the screensaver settings, or copy .env.example to .env, first.' }
        $lines = Get-Content $settings -Encoding utf8
        foreach ($setting in 'FACET_FOLDER', 'PHOTO_FOLDER') {
            if (-not ($lines -match "^$setting=\s*\S")) { throw "$setting is empty in $settings." }
        }
        $folder = ($lines | Select-String '^FACET_FOLDER=(.+)$').Matches[0].Groups[1].Value.Trim()
        $python = Join-Path $folder 'venv\Scripts\pythonw.exe'
        if (-not (Test-Path $python)) { throw "There is no $python. The task needs a copy of Facet with its Python environment in the folder venv." }
        $run = New-ScheduledTaskAction -Execute $python -Argument "`"$(Join-Path $PSScriptRoot 'scan.py')`"" -WorkingDirectory $folder
        $user = "$env:USERDOMAIN\$env:USERNAME"
        # Starts at sign-in, because only then can it reach the network share. The hourly start does nothing while it runs.
        $when = @(
            New-ScheduledTaskTrigger -AtLogOn -User $user
            New-ScheduledTaskTrigger -Once -At (Get-Date) -RepetitionInterval (New-TimeSpan -Hours 1)
        )
        $rules = New-ScheduledTaskSettingsSet -MultipleInstances IgnoreNew -ExecutionTimeLimit ([TimeSpan]::Zero) -StartWhenAvailable `
            -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
        Stop-Scan
        Register-ScheduledTask -TaskName $name -Action $run -Trigger $when -Settings $rules -User $user -Force `
            -Description 'Scores photos while nobody uses this PC, and keeps the scores file fresh.' | Out-Null
        Start-ScheduledTask -TaskName $name
        Start-Sleep 8
        Show-Scan
    }
    'show' { Show-Scan }
    'delete' {
        Unregister-ScheduledTask -TaskName $name -Confirm:$false
        Stop-Scan
        'The scheduled task is gone. Scores, settings and logs stay.'
    }
    'pause' {
        New-Item -ItemType File -Force $paused | Out-Null
        'Paused for 6 hours. The scan stops within a minute.'
    }
    'resume' {
        Remove-Item $paused -ErrorAction SilentlyContinue
        'Resumed. The scan starts once nobody uses the PC and the graphics card is free.'
    }
}
