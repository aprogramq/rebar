param(
    [string]$WixPath,

    [ValidateSet('x64', 'arm64')]
    [string[]]$Architecture = @('x64', 'arm64'),

    [string]$ReleaseVersion
)

$ErrorActionPreference = 'Stop'

$projectRoot = Split-Path -Parent $PSScriptRoot

$targets = @{
    x64 = 'x86_64-pc-windows-msvc'
    arm64 = 'aarch64-pc-windows-msvc'
}

Push-Location $projectRoot

try {
    $metadata = cargo metadata --no-deps --format-version 1 --locked | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) {
        throw 'Failed to read Cargo metadata.'
    }

    $version = $metadata.packages[0].version
    if ($ReleaseVersion) {
        $version = $ReleaseVersion
    }

    if ($version -notmatch '^\d+\.\d+\.\d+$') {
        throw "Version '$version' must contain three numeric components for Windows Installer."
    }

    $installerDirectory = Join-Path $metadata.target_directory 'installer'
    $releaseDirectory = Join-Path $metadata.target_directory "dist/$version"
    $toolsDirectory = Join-Path $metadata.target_directory 'installer-tools'

    New-Item -ItemType Directory -Force $installerDirectory | Out-Null

    $localCargoConfig = Join-Path $PSScriptRoot 'cargo.local.toml'
    $cargoArguments = @()

    if (Test-Path -LiteralPath $localCargoConfig -PathType Leaf) {
        $cargoArguments = @('--config', $localCargoConfig)
    }

    $wixVersion = '5.0.2'
    $wixArguments = @()

    if (-not $WixPath) {
        $wixDirectory = Join-Path $toolsDirectory 'wix'
        $wixAssembly = Join-Path $wixDirectory 'tools/net6.0/any/wix.dll'

        if (-not (Test-Path -LiteralPath $wixAssembly -PathType Leaf)) {
            New-Item -ItemType Directory -Force $toolsDirectory | Out-Null

            $wixPackage = Join-Path $toolsDirectory 'wix.zip'
            $wixUrl = "https://api.nuget.org/v3-flatcontainer/wix/$wixVersion/wix.$wixVersion.nupkg"

            Invoke-WebRequest -UseBasicParsing -Uri $wixUrl -OutFile $wixPackage

            $expectedHash = 'F30EF0C74E2A986126539C5780BE93AC24E8136EAF723B1937B26272703AE173'
            if ((Get-FileHash -LiteralPath $wixPackage).Hash -ne $expectedHash) {
                throw 'WiX package checksum mismatch.'
            }

            Expand-Archive -LiteralPath $wixPackage -DestinationPath $wixDirectory -Force
        }

        $WixPath = 'dotnet'
        $wixArguments = @('exec', '--roll-forward', 'Major', $wixAssembly)
    } elseif ($WixPath -ne 'wix') {
        $WixPath = (Resolve-Path -LiteralPath $WixPath).Path
    }

    $builds = @()

    foreach ($platform in $Architecture) {
        $platform = $platform.ToLowerInvariant()
        $target = $targets[$platform]
        $runtimeConfig = "target.$target.rustflags=['-C', 'target-feature=+crt-static']"

        cargo build --release --locked --target $target @cargoArguments --config $runtimeConfig
        if ($LASTEXITCODE -ne 0) {
            throw "Failed to build Rebar for $platform."
        }

        $name = "rebar-$version-$platform"
        $builds += [pscustomobject]@{
            Architecture = $platform
            Name = $name
            Executable = Join-Path $metadata.target_directory "$target/release/rebar.exe"
            Installer = Join-Path $installerDirectory "$name-installer.msi"
        }
    }

    Push-Location $installerDirectory
    try {
        $uiExtension = "WixToolset.UI.wixext/$wixVersion"

        & $WixPath @wixArguments extension add $uiExtension
        if ($LASTEXITCODE -ne 0) {
            throw 'Failed to obtain the WiX UI extension.'
        }

        foreach ($build in $builds) {
            & $WixPath @wixArguments build (Join-Path $PSScriptRoot 'rebar.wxs') `
                -arch $build.Architecture `
                -ext $uiExtension `
                -d "ProductVersion=$version" `
                -d "ExecutablePath=$($build.Executable)" `
                -pdbtype none `
                -out $build.Installer

            if ($LASTEXITCODE -ne 0) {
                throw "Failed to build the MSI package for $($build.Architecture)."
            }
        }
    } finally {
        Pop-Location
    }

    New-Item -ItemType Directory -Force $releaseDirectory | Out-Null

    foreach ($build in $builds) {
        $executableOutput = Join-Path $releaseDirectory "$($build.Name).exe"
        $installerOutput = Join-Path $releaseDirectory (Split-Path -Leaf $build.Installer)

        Copy-Item -LiteralPath $build.Executable -Destination $executableOutput -Force
        Copy-Item -LiteralPath $build.Installer -Destination $installerOutput -Force

        Get-Item -LiteralPath $executableOutput, $installerOutput
    }
} finally {
    Pop-Location
}
