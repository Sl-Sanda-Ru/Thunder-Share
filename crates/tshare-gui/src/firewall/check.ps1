# $exe, $tcp and $udp are supplied by the Rust caller ($exe as a single-quoted literal).
# Reads the effective (ActiveStore) policy without elevation. Output is JSON built from enum
# names and numbers, never from display text, so the Windows display language does not matter.
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$profiles = @(Get-NetFirewallProfile -PolicyStore ActiveStore | ForEach-Object {
    $bit = switch ([string]$_.Name) { 'Domain' { 1 } 'Private' { 2 } 'Public' { 4 } }
    if (!$bit) { throw 'Unknown firewall profile' }
    [pscustomobject]@{
        bit = $bit
        enabled = ([string]$_.Enabled -ne 'False')
        allow_rules = ([string]$_.AllowInboundRules -ne 'False')
        default_allow = ([string]$_.DefaultInboundAction -eq 'Allow')
    }
})
# Profiles of the networks connected right now. $null (query failed) means "check every profile".
$active = $null
try {
    $active = @(Get-NetConnectionProfile -ErrorAction Stop | ForEach-Object {
        switch ([string]$_.NetworkCategory) { 'DomainAuthenticated' { 1 } 'Private' { 2 } 'Public' { 4 } }
    })
} catch { $active = $null }

function Test-Port($list, [int]$want) {
    foreach ($item in @($list)) {
        foreach ($p in ([string]$item).Split(',')) {
            $p = $p.Trim()
            if ($p -eq 'Any' -or $p -eq '*') { return $true }
            if ($p -match '^\d+$' -and [int]$p -eq $want) { return $true }
            if ($p -match '^(\d+)\s*-\s*(\d+)$' -and [int]$Matches[1] -le $want -and $want -le [int]$Matches[2]) { return $true }
        }
    }
    return $false
}
function Test-Protocol([string]$proto, [string]$name, [string]$number) {
    $proto -eq $name -or $proto -eq $number -or $proto -eq 'Any' -or $proto -eq '256'
}

# Bulk queries joined on InstanceID; one query per rule would take far longer.
$ports = @{}
foreach ($f in @(Get-NetFirewallPortFilter -PolicyStore ActiveStore)) { $ports[[string]$f.InstanceID] = $f }
$services = @{}
foreach ($f in @(Get-NetFirewallServiceFilter -PolicyStore ActiveStore)) { $services[[string]$f.InstanceID] = $f }
# Candidate rules: value $false = scoped to this executable, $true = any program (port-scoped).
$candidates = @{}
foreach ($a in @(Get-NetFirewallApplicationFilter -PolicyStore ActiveStore)) {
    $id = [string]$a.InstanceID
    $program = [string]$a.Program
    if ($program -ne 'Any') {
        if ([Environment]::ExpandEnvironmentVariables($program) -eq $exe) { $candidates[$id] = $false }
        continue
    }
    # Rules for a packaged app or a service never apply to this program.
    if ([string]$a.Package -like 'S-1-15-*') { continue }
    $svc = $services[$id]
    if ($svc -and [string]$svc.Service -ne 'Any') { continue }
    $port = $ports[$id]
    if (!$port) { continue }
    $proto = [string]$port.Protocol
    if (((Test-Protocol $proto 'TCP' '6') -and (Test-Port $port.LocalPort $tcp)) -or
        ((Test-Protocol $proto 'UDP' '17') -and (Test-Port $port.LocalPort $udp))) {
        $candidates[$id] = $true
    }
}
$rules = @(Get-NetFirewallRule -PolicyStore ActiveStore -Direction Inbound -Enabled True |
    ForEach-Object {
        $rule = $_
        $id = [string]$rule.InstanceID
        if (!$id) { $id = [string]$rule.Name }
        if (!$candidates.ContainsKey($id)) { return }
        $port = $ports[$id]
        if (!$port) { $port = $rule | Get-NetFirewallPortFilter }
        $address = $rule | Get-NetFirewallAddressFilter
        $interface = $rule | Get-NetFirewallInterfaceFilter
        $type = $rule | Get-NetFirewallInterfaceTypeFilter
        $service = $rule | Get-NetFirewallServiceFilter
        $security = $rule | Get-NetFirewallSecurityFilter
        [pscustomobject]@{
            profiles = [int]$rule.Profile
            block = ([string]$rule.Action -eq 'Block')
            any_program = [bool]$candidates[$id]
            protocol = [string]$port.Protocol
            ports = @($port.LocalPort | ForEach-Object { [string]$_ })
            unrestricted = (($address.LocalAddress -join ',') -eq 'Any' -and
                ($address.RemoteAddress -join ',') -eq 'Any' -and
                ($port.RemotePort -join ',') -eq 'Any' -and
                ($interface.InterfaceAlias -join ',') -eq 'Any' -and
                [string]$type.InterfaceType -eq 'Any' -and
                [string]$service.Service -eq 'Any' -and
                [string]$security.Authentication -eq 'NotRequired')
        }
    })
[pscustomobject]@{ profiles = $profiles; active = $active; rules = $rules } | ConvertTo-Json -Depth 5 -Compress
