# Installs the latest release of Velo for the current user, without
# administrator rights:
#
#   irm https://raw.githubusercontent.com/Matnazar-Matnazarov/velo/main/install.ps1 | iex
#
# The same line again updates it. Windows removes it under "Installed apps".
# $env:VELO_VERSION = "0.3.0" picks a version, $env:VELO_URL another place to
# load the files from.
& {
    $ErrorActionPreference = "Stop"
    # The progress bar of old PowerShells makes downloads many times slower,
    # and they do not try TLS 1.2 by themselves.
    $ProgressPreference = "SilentlyContinue"
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor 3072

    $repo = "https://github.com/Matnazar-Matnazarov/velo"
    if (-not [Environment]::Is64BitOperatingSystem) { throw "Velo needs a 64-bit Windows." }
    $from = if ($env:VELO_URL) { $env:VELO_URL }
        elseif ($env:VELO_VERSION) { "$repo/releases/download/v$($env:VELO_VERSION.TrimStart('v'))" }
        else { "$repo/releases/latest/download" }

    function Load($url, $file) {
        foreach ($wait in 1, 2, 4, 0) {
            try { return Invoke-WebRequest -UseBasicParsing $url -OutFile $file }
            catch {
                # An answer, such as "not found", will not change; no answer may.
                if ($_.Exception.Response -or -not $wait) { throw "Cannot load ${url}: $_" }
                Start-Sleep $wait
            }
        }
    }

    $work = Join-Path ([IO.Path]::GetTempPath()) "velo-$([Guid]::NewGuid())"
    New-Item -ItemType Directory $work | Out-Null
    try {
        Load "$from/SHA256SUMS" "$work\sums"
        $found = Select-String -Path "$work\sums" -Pattern '^([0-9a-f]{64}) [ *](velo-(.+)-windows-x86_64-setup\.exe)$' |
            Select-Object -First 1
        if (-not $found) { throw "This release has nothing for Windows." }
        $hash, $file, $version = $found.Matches[0].Groups[1..3].Value

        Write-Host "Loading Velo $version"
        Load "$from/$file" "$work\$file"
        if ((Get-FileHash "$work\$file" -Algorithm SHA256).Hash -ne $hash) {
            throw "$file is not what the release says it is; nothing was installed."
        }
        $setup = Start-Process -Wait -PassThru "$work\$file" /S
        if ($setup.ExitCode -ne 0) { throw "The installer ended with $($setup.ExitCode)." }
        Write-Host "Installed Velo $version. It is in the Start menu."
    }
    finally {
        Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
    }
}
