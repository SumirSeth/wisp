param(
    [Parameter(Mandatory = $true)][string]$Package,
    [Parameter(Mandatory = $true)][string]$DataDirectory
)

$ErrorActionPreference = 'Stop'
$source = Get-Item -LiteralPath $Package
$id = $source.Name
if (!$source.PSIsContainer -or $id.Length -gt 48 -or
    $id -cnotmatch '^[a-z]([a-z0-9-]*[a-z0-9])?@[a-z]([a-z0-9-]*[a-z0-9])?$') {
    throw 'The package folder must be named for its plugin ID, such as media@wisp.'
}
$files = @(Get-ChildItem -LiteralPath $source.FullName -Force)
if (!($files.Name -ccontains 'plugin.toml') -or
    ($files | Where-Object { $_.PSIsContainer -or ($_.Attributes -band [IO.FileAttributes]::ReparsePoint) })) {
    throw 'The package must contain plugin.toml and only regular files.'
}
$root = Join-Path ($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($DataDirectory)) 'plugins'
$destination = Join-Path $root $id
if (Test-Path -LiteralPath $destination) {
    throw "A plugin folder already exists at $destination."
}
[IO.Directory]::CreateDirectory($root) | Out-Null
$stage = Join-Path $root ([guid]::NewGuid().ToString('N'))
[IO.Directory]::CreateDirectory($stage) | Out-Null
try {
    foreach ($file in $files) {
        Copy-Item -LiteralPath $file.FullName -Destination $stage
    }
    [IO.Directory]::Move($stage, $destination)
} finally {
    if (Test-Path -LiteralPath $stage) {
        foreach ($file in $files) {
            $stagedFile = Join-Path $stage $file.Name
            if (Test-Path -LiteralPath $stagedFile) {
                Remove-Item -LiteralPath $stagedFile
            }
        }
        [IO.Directory]::Delete($stage)
    }
}
Write-Output $destination
