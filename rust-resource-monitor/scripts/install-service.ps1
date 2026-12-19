#Requires -RunAsAdministrator
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$name = 'RustResourceMonitor'
$source = Split-Path -Parent $PSScriptRoot
$binary = Join-Path $source 'target\release\rust-resource-monitor.exe'
$viewer = Join-Path $source 'target\release\monitor-viewer.exe'
$binRoot = Join-Path $env:ProgramFiles $name
$dataRoot = Join-Path $env:ProgramData $name
$logRoot = Join-Path $dataRoot 'data'
$installedBinary = Join-Path $binRoot 'rust-resource-monitor.exe'

if ((Get-Service -Name $name -ErrorAction SilentlyContinue) -or
    (Test-Path -LiteralPath $binRoot) -or (Test-Path -LiteralPath $dataRoot)) {
    throw 'The service or its installation directories already exist. Review the existing installation first.'
}
foreach ($file in @($binary, $viewer, (Join-Path $source 'monitor.toml'))) {
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) {
        throw "Missing $file. Run cargo build --release --bins --locked first."
    }
}

function Set-ProtectedDirectory {
    param([string]$Path, [string]$ServiceSid, [string]$ServiceRights = 'ReadAndExecute')
    $acl = [System.Security.AccessControl.DirectorySecurity]::new()
    $acl.SetAccessRuleProtection($true, $false)
    $rules = @{
        'S-1-5-18' = 'FullControl'
        'S-1-5-32-544' = 'FullControl'
        'S-1-5-32-545' = 'ReadAndExecute'
    }
    if ($ServiceSid) { $rules[$ServiceSid] = $ServiceRights }
    foreach ($entry in $rules.GetEnumerator()) {
        $sid = [System.Security.Principal.SecurityIdentifier]::new($entry.Key)
        $rule = [System.Security.AccessControl.FileSystemAccessRule]::new(
            $sid, $entry.Value, 'ContainerInherit,ObjectInherit', 'None', 'Allow')
        $acl.AddAccessRule($rule)
    }
    $acl.SetOwner([System.Security.Principal.SecurityIdentifier]::new('S-1-5-32-544'))
    Set-Acl -LiteralPath $Path -AclObject $acl
}

function Invoke-SC {
    & "$env:SystemRoot\System32\sc.exe" @args
    if ($LASTEXITCODE -ne 0) { throw "sc.exe returned $LASTEXITCODE." }
}

$created = $false
try {
    New-Item -ItemType Directory -Path $binRoot | Out-Null
    Set-ProtectedDirectory -Path $binRoot
    Copy-Item -LiteralPath $binary, $viewer -Destination $binRoot

    $imagePath = '"' + $installedBinary + '" --service'
    $service = @{
        Name = $name
        BinaryPathName = $imagePath
        StartupType = 'Manual'
        DisplayName = 'Rust Resource Monitor'
        Description = 'Records local CPU, RAM, disk and network usage.'
    }
    New-Service @service | Out-Null
    $created = $true
    Invoke-SC config $name obj= ("NT SERVICE\" + $name)
    $identity = [System.Security.Principal.NTAccount]::new('NT SERVICE', $name)
    $sid = $identity.Translate([System.Security.Principal.SecurityIdentifier]).Value

    Set-ProtectedDirectory -Path $binRoot -ServiceSid $sid
    New-Item -ItemType Directory -Path $dataRoot | Out-Null
    Set-ProtectedDirectory -Path $dataRoot -ServiceSid $sid
    Copy-Item -LiteralPath (Join-Path $source 'monitor.toml') -Destination $dataRoot
    New-Item -ItemType Directory -Path $logRoot | Out-Null
    Set-ProtectedDirectory -Path $logRoot -ServiceSid $sid -ServiceRights Modify

    Start-Service -Name $name
    Set-Service -Name $name -StartupType Automatic
    Get-Service -Name $name
    Write-Host "Viewer: $(Join-Path $binRoot 'monitor-viewer.exe')"
} catch {
    if ($created) {
        Stop-Service -Name $name -ErrorAction SilentlyContinue
        & "$env:SystemRoot\System32\sc.exe" delete $name | Out-Host
    }
    throw
}
