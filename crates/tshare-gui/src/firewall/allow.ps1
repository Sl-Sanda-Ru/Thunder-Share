# $exe, $tcp, $udp and $errFile are supplied by Rust. Only this executable's local rules change.
# Runs elevated in a hidden window, so errors go to $errFile for the app to show.
$ErrorActionPreference = 'Stop'
try {
    # A block created by declining the Windows prompt overrides an allow rule.
    Get-NetFirewallApplicationFilter -PolicyStore PersistentStore |
        Where-Object { [Environment]::ExpandEnvironmentVariables($_.Program) -eq $exe } |
        Get-NetFirewallRule |
        Where-Object { $_.Enabled -eq 'True' -and $_.Direction -eq 'Inbound' -and $_.Action -eq 'Block' } |
        Disable-NetFirewallRule
    $sha = [Security.Cryptography.SHA256]::Create()
    try { $id = ([BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($exe.ToLowerInvariant())))).Replace('-', '') }
    finally { $sha.Dispose() }
    foreach ($item in @(@('TCP', $tcp), @('UDP', $udp))) {
        $name = 'ThunderShare-' + $id + '-' + $item[0] + '-' + $item[1]
        $existing = @(Get-NetFirewallRule -PolicyStore PersistentStore | Where-Object { $_.Name -eq $name })
        if ($existing.Count) { $existing | Remove-NetFirewallRule }
        New-NetFirewallRule -PolicyStore PersistentStore -Name $name -DisplayName ('Thunder Share (' + $item[0] + ')') `
            -Direction Inbound -Action Allow -Enabled True -Profile Any -Program $exe `
            -Protocol $item[0] -LocalPort $item[1] | Out-Null
    }
    exit 0
} catch {
    try { [IO.File]::WriteAllText($errFile, ($_ | Out-String).Trim()) } catch {}
    Write-Error $_ -ErrorAction Continue
    exit 1
}
