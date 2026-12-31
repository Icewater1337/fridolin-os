netsh advfirewall set allprofiles state off
netsh advfirewall firewall add rule name=agent dir=in action=allow protocol=TCP localport=8000 profile=any
powercfg /change monitor-timeout-ac 0
schtasks /create /tn agent /sc onstart /ru SYSTEM /rl highest /f /tr "powershell -ExecutionPolicy Bypass -File C:\agent.ps1"
powershell -Command "Set-ScheduledTask agent -Settings (New-ScheduledTaskSettingsSet -Priority 4 -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit 0)"
schtasks /run /tn agent
