#requires -Version 7.0

$ErrorActionPreference = 'Stop'
if (-not $IsWindows -or [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64') {
    throw 'SorceryVoice requires Windows x64.'
}

Push-Location -LiteralPath $PSScriptRoot
try {
    $target = 'x86_64-pc-windows-msvc'
    $compiler = & rustc -vV
    if ($LASTEXITCODE -ne 0 -or $compiler -notcontains "host: $target") {
        throw "The active Rust host must be $target."
    }

    $version = $null
    $inPackage = $false
    foreach ($line in Get-Content -LiteralPath 'Cargo.toml') {
        if ($line -match '^\s*\[') {
            $inPackage = $line -cmatch '^\s*\[workspace\.package\]\s*(?:#.*)?$'
        }
        elseif ($inPackage -and $line -cmatch '^\s*version\s*=\s*["''](\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?)["'']\s*(?:#.*)?$') {
            $version = $Matches[1]
            break
        }
    }
    if (-not $version) {
        throw 'Cannot read workspace.package.version from Cargo.toml.'
    }

    $docs = 'README.md', 'CLIENT.md', 'SERVER.md', 'MANAGER.md', 'AUDIO.md', 'PROTOCOL.md', 'PERFORMANCE.md', 'SorceryVoice.png'
    $files = foreach ($doc in $docs) {
        Get-Item -LiteralPath $doc
    }

    & cargo build --release --locked --bins -p sorcery-client -p sorcery-server -p sorcery-server-manager --target-dir target --target $target
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed with exit code $LASTEXITCODE."
    }
    foreach ($binary in 'sorcery-client.exe', 'sorcery-server.exe', 'sorcery-server-manager.exe') {
        $files += Get-Item -LiteralPath "target/$target/release/$binary"
    }

    $dist = Join-Path $PSScriptRoot 'dist'
    $null = [IO.Directory]::CreateDirectory($dist)
    $name = "SorceryVoice-$version-windows-x64.zip"
    $zip = Join-Path $dist $name
    $temp = Join-Path $dist ([guid]::NewGuid().ToString('N') + '.zip')
    try {
        $archive = [IO.Compression.ZipFile]::Open($temp, [IO.Compression.ZipArchiveMode]::Create)
        try {
            foreach ($file in $files) {
                $level = if ([Environment]::Version.Major -ge 6) { [IO.Compression.CompressionLevel]::SmallestSize } else { [IO.Compression.CompressionLevel]::Optimal }
                $null = [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $file.FullName, $file.Name, $level)
            }
        }
        finally {
            $archive.Dispose()
        }

        $hash = (Get-FileHash -LiteralPath $temp -Algorithm SHA256).Hash.ToLowerInvariant()
        [IO.File]::WriteAllText("$temp.sha256", "$hash  $name`n", [Text.Encoding]::ASCII)
        [IO.File]::Move($temp, $zip, $true)
        [IO.File]::Move("$temp.sha256", "$zip.sha256", $true)
    }
    finally {
        [IO.File]::Delete($temp)
        [IO.File]::Delete("$temp.sha256")
    }
}
finally {
    Pop-Location
}
