Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$tokens = $null
$errors = $null
$path = Join-Path $PSScriptRoot "../../scripts/install/install.ps1"
$installer = [System.Management.Automation.Language.Parser]::ParseFile(
    $path, [ref]$tokens, [ref]$errors
)
if ($errors.Count -ne 0) {
    throw "Installer parse errors: $($errors -join '; ')"
}
$switches = @($installer.FindAll({
    param($node)
    $node -is [System.Management.Automation.Language.SwitchStatementAst] -and
        $node.Condition.Extent.Text -eq '$architecture'
}, $true))
if ($switches.Count -ne 1) {
    throw "Expected exactly one installer architecture switch"
}

# Evaluate only the architecture mapping, not the downloading/installing script.
$mapping = [scriptblock]::Create($switches[0].Extent.Text)
function Get-InstallerTarget($architecture) {
    $target = $null
    $npmTag = $null
    . $mapping
    return "$target/$npmTag"
}
if ((Get-InstallerTarget "Arm64") -cne "aarch64-pc-windows-msvc/win32-arm64" -or
    (Get-InstallerTarget "X64") -cne "x86_64-pc-windows-msvc/win32-x64") {
    throw "Installer target mapping differs from the supported Windows release targets"
}
try {
    Get-InstallerTarget "X86"
    throw "Installer accepted an unsupported architecture"
} catch {
    if ($_.Exception.Message -ne "Unsupported architecture: X86") {
        throw
    }
}
if ($env:EXPECTED_TARGET) {
    $actual = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture
    if ((Get-InstallerTarget $actual).Split("/")[0] -cne $env:EXPECTED_TARGET) {
        throw "Runner OS architecture $actual does not match target $env:EXPECTED_TARGET"
    }
}
Write-Host "Windows installer architecture mapping passed"
