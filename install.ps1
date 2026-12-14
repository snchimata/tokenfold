# Install the paired native binaries from one explicitly selected Tokenfold release.
[CmdletBinding()]
param([Parameter(Mandatory = $true)][string]$Tag, [string]$InstallRoot)

$ErrorActionPreference = 'Stop'
$tagPattern = '^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[A-Za-z0-9]+([.-][A-Za-z0-9]+)*)?\z'
if ($Tag.Length -gt 80 -or $Tag -cnotmatch $tagPattern) {
    throw 'Specify an explicit version tag (for example v0.7.0).'
}
$arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
if ($env:OS -ne 'Windows_NT' -or $arch -ne 'AMD64') { throw 'Unsupported platform (Windows x64 is required).' }
if (-not $InstallRoot) { $InstallRoot = Join-Path $env:LOCALAPPDATA 'Tokenfold\install' }
if ($InstallRoot -notmatch '^[A-Za-z]:[\\/]') { throw 'Install root must be an absolute local path.' }
$root = [IO.Path]::GetFullPath($InstallRoot).TrimEnd([char[]]@('\', '/'))
if ($root.Length -le 2) { throw 'Install root must not be a drive root.' }

$repo = 'snchimata/tokenfold'
$asset = 'tokenfold-x86_64-pc-windows-msvc.tar.gz'
$base = "https://github.com/$repo/releases/download/$Tag"
# Before 8.4, curl cannot enforce --max-filesize on a response without Content-Length.
$curlVersion = @(& curl.exe -q --version)
if ($LASTEXITCODE -ne 0 -or $curlVersion.Count -lt 1 -or $curlVersion[0] -cnotmatch '^curl (\d+\.\d+\.\d+)\b' -or
    [version]$Matches[1] -lt [version]'8.4.0') { throw 'curl 8.4 or newer is required.' }
$scratch = Join-Path ([IO.Path]::GetTempPath()) ('tokenfold-install-' + [guid]::NewGuid().ToString('N'))
$stage = $null
$binaries = @('tokenfold.exe', 'tokenfold-proxy.exe')
$reparse = [IO.FileAttributes]::ReparsePoint
[void][IO.Directory]::CreateDirectory($scratch)
$tarOptions = $env:TAR_OPTIONS
$env:TAR_OPTIONS = $null

function Download-Asset($Name, $Limit) {
    $file = Join-Path $scratch $Name
    & curl.exe -q --fail --silent --show-error --location --proto '=https' --proto-redir '=https' `
        --max-redirs 4 --max-time 120 --max-filesize $Limit --output $file "$base/$Name"
    if ($LASTEXITCODE -ne 0) { throw 'Release download failed.' }
    if ((Get-Item -LiteralPath $file).Length -gt $Limit) { throw 'Release download exceeds its size limit.' }
}

function Get-Sha256($Path) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        $file = [IO.File]::OpenRead($Path)
        try { [BitConverter]::ToString($sha.ComputeHash($file)).Replace('-', '') }
        finally { $file.Dispose() }
    } finally { $sha.Dispose() }
}

function Expand-ArchiveBounded($Bundle, $Archive) {
    $inputFile = [IO.File]::OpenRead($Bundle)
    try {
        $gzip = [IO.Compression.GZipStream]::new($inputFile, [IO.Compression.CompressionMode]::Decompress, $true)
        try {
            $outputFile = [IO.File]::Open($Archive, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
            try {
                $buffer = New-Object byte[] 65536
                $size = 0L
                while (($read = $gzip.Read($buffer, 0, $buffer.Length)) -gt 0) {
                    $size += $read
                    if ($size -gt 134234112) { throw 'Oversized release archive.' }
                    $outputFile.Write($buffer, 0, $read)
                }
            } finally { $outputFile.Dispose() }
        } finally { $gzip.Dispose() }
    } finally { $inputFile.Dispose() }
}

function Test-Install($Destination, $Extracted) {
    $directory = Get-Item -LiteralPath $Destination -Force
    if (-not $directory.PSIsContainer -or ($directory.Attributes -band $reparse) -or
        @(Get-ChildItem -LiteralPath $Destination -Force).Count -ne 2) { return $false }
    foreach ($binary in $binaries) {
        $file = Get-Item -LiteralPath (Join-Path $Destination $binary) -Force -ErrorAction SilentlyContinue
        $verified = Join-Path $Extracted $binary
        if (-not $file -or $file.PSIsContainer -or ($file.Attributes -band $reparse) -or
            $file.Length -ne (Get-Item -LiteralPath $verified).Length -or
            (Get-Sha256 $file.FullName) -cne (Get-Sha256 $verified)) { return $false }
    }
    return $true
}

try {
    Download-Asset 'SHA256SUMS' 65536
    $rows = @(Get-Content -LiteralPath (Join-Path $scratch 'SHA256SUMS') | Where-Object {
        $fields = $_ -split '\s+'
        $fields.Count -ge 2 -and ($fields[1] -ceq $asset -or $fields[1] -ceq "*$asset")
    })
    if ($rows.Count -ne 1) { throw 'Missing or duplicate archive checksum.' }
    $row = [regex]::Match($rows[0], '^([0-9a-fA-F]{64}) [ *]' + [regex]::Escape($asset) + '\z')
    if (-not $row.Success) { throw 'Invalid archive checksum.' }
    Download-Asset $asset 134217728
    $bundle = Join-Path $scratch $asset
    if ((Get-Sha256 $bundle) -ine $row.Groups[1].Value) {
        throw 'Archive SHA-256 verification failed.'
    }
    if (Get-Command gh -ErrorAction SilentlyContinue) {
        $priorPrompt = $env:GH_PROMPT_DISABLED
        try {
            $env:GH_PROMPT_DISABLED = '1'
            & gh attestation verify $bundle --hostname github.com --repo $repo `
                --signer-workflow "$repo/.github/workflows/release.yml" --source-ref "refs/tags/$Tag" `
                --deny-self-hosted-runners | Out-Null
        } finally { $env:GH_PROMPT_DISABLED = $priorPrompt }
        if ($LASTEXITCODE -ne 0) { throw 'Archive attestation verification failed.' }
    } else {
        Write-Warning 'GitHub CLI not found; verified SHA-256 only, not release provenance.'
    }

    $archive = Join-Path $scratch 'archive.tar'
    try { Expand-ArchiveBounded $bundle $archive }
    catch { throw 'Invalid or oversized release archive.' }
    # Git Bash tar treats a drive letter in the archive path as a remote host.
    $tar = Join-Path ([Environment]::SystemDirectory) 'tar.exe'
    if (![Environment]::Is64BitProcess) { $tar = Join-Path $env:SystemRoot 'Sysnative\tar.exe' }
    $members = @(& $tar -tf $archive)
    if ($LASTEXITCODE -ne 0 -or $members.Count -ne 2 -or
        'tokenfold.exe' -cnotin $members -or 'tokenfold-proxy.exe' -cnotin $members) {
        throw 'Unexpected release archive members.'
    }
    $details = @(& $tar --numeric-owner -tvf $archive)
    if ($LASTEXITCODE -ne 0 -or $details.Count -ne 2) { throw 'Invalid release archive.' }
    foreach ($entry in $details) {
        $regular = [regex]::Match($entry, '^-[rwxstST-]{9}\s+(?:\d+/\d+|\d+\s+\d+\s+\d+)\s+(\d{1,8})\s')
        if (-not $regular.Success -or [int]$regular.Groups[1].Value -lt 1 -or [int]$regular.Groups[1].Value -gt 67108864) {
            throw 'Invalid release archive entries.'
        }
    }
    $extracted = Join-Path $scratch 'verified'
    [void][IO.Directory]::CreateDirectory($extracted)
    & $tar -xf $archive --no-same-owner --no-same-permissions -C $extracted -- $binaries
    if ($LASTEXITCODE -ne 0) { throw 'Could not unpack release archive.' }
    foreach ($binary in $binaries) {
        $file = Get-Item -LiteralPath (Join-Path $extracted $binary) -Force
        if ($file.PSIsContainer -or ($file.Attributes -band $reparse) -or $file.Length -lt 1) {
            throw 'Invalid executable in release archive.'
        }
    }

    $parent = Get-Item -LiteralPath $root -Force -ErrorAction SilentlyContinue
    if ($parent -and (-not $parent.PSIsContainer -or ($parent.Attributes -band $reparse))) {
        throw 'Install root must be an ordinary directory.'
    }
    [void][IO.Directory]::CreateDirectory($root)
    $destination = Join-Path $root $Tag
    if (-not (Get-Item -LiteralPath $destination -Force -ErrorAction SilentlyContinue)) {
        $stage = Join-Path $root ('.tokenfold-install-' + [guid]::NewGuid().ToString('N'))
        [void][IO.Directory]::CreateDirectory($stage)
        foreach ($binary in $binaries) {
            Copy-Item -LiteralPath (Join-Path $extracted $binary) -Destination (Join-Path $stage $binary)
        }
        try { [IO.Directory]::Move($stage, $destination); $stage = $null }
        catch [IO.IOException] {
            # Directory.Move never replaces or nests under a concurrently published destination.
            if (-not (Get-Item -LiteralPath $destination -Force -ErrorAction SilentlyContinue)) { throw }
        }
    }
    if (-not (Test-Install $destination $extracted)) { throw 'Destination contains different or unmanaged files.' }
    Write-Output "Tokenfold binaries: $destination"
} finally {
    $env:TAR_OPTIONS = $tarOptions
    if ($stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
    Remove-Item -LiteralPath $scratch -Recurse -Force
}
