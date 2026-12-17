function Register-EnrolledRecovery([string]$Root, [string]$Helper, [switch]$Replace) {
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -MultipleInstances IgnoreNew -ExecutionTimeLimit (New-TimeSpan -Minutes 10)
    $principal = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
    $action = New-ScheduledTaskAction -Execute $Helper -Argument ('--run "{0}"' -f $Root)
    $triggers = @((New-ScheduledTaskTrigger -AtStartup), (New-ScheduledTaskTrigger -AtLogOn), (New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(1) -RepetitionInterval (New-TimeSpan -Minutes 1)))
    Register-ScheduledTask -TaskPath '\' -TaskName 'NearDesk-update-recovery' -Action $action -Trigger $triggers -Settings $settings -Principal $principal -Force:$Replace | Out-Null
    return $action.Arguments
}
