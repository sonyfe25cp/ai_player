# Windows PowerShell 5.1 / PowerShell 7
[CmdletBinding()]
param([switch]$PushOnly)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$expectedRemote = 'https://github.com/sonyfe25cp/ai_player.git'
$sources = @(
    '.gitignore', 'Cargo.toml', 'Cargo.lock', 'VERSION', '打包.cmd',
    'scripts/package.ps1', 'scripts/install-voices.ps1', 'scripts/install-edge-voices.ps1',
    'scripts/install-sensevoice.ps1',
    'data/forever.json', 'src/**/*.rs', 'tests/**/*.rs'
)

function Invoke-ProjectGit {
    & git @args
    if ($LASTEXITCODE -ne 0) { throw "Git 操作失败，退出码 $LASTEXITCODE。" }
}

function Send-ProjectCode {
    # Inspect every outgoing commit, including local commits made outside this script.
    $exclude = $sources | ForEach-Object { ":(top,glob,exclude)$_" }
    $other = Invoke-ProjectGit rev-list --full-history -1 HEAD --not --remotes=origin -- . @exclude
    if ($other) { throw "提交 $other 含源码清单之外的文件，已阻止推送。" }
    # Git for Windows does not automatically inherit the Windows proxy.
    # Respect explicit Git / environment settings and scope fallback to this push.
    $network = @()
    if (!$env:HTTPS_PROXY -and !$env:ALL_PROXY) {
        $null = git config --get-urlmatch http.proxy $expectedRemote
        if ($LASTEXITCODE -eq 1) {
            $proxy = [Net.WebRequest]::GetSystemWebProxy().GetProxy([uri]$expectedRemote)
            if ($proxy -and $proxy.IsLoopback -and $proxy.Scheme -eq 'http' -and !$proxy.UserInfo) {
                $network = @('-c', "http.https://github.com/.proxy=$($proxy.GetLeftPart([UriPartial]::Authority))")
            }
        }
    }
    try {
        Invoke-ProjectGit @network -c push.followTags=false push -u origin "HEAD:refs/heads/$branch"
    } catch {
        throw 'GitHub 推送失败，本地提交已保留。检查网络或远端分支后，执行 .\打包.cmd --push-only 重试，无需重新打包。'
    }
}

function Get-ResourceCompiler {
    $tool = Get-Command rc.exe -ErrorAction SilentlyContinue
    if ($tool) { return $tool.Source }
    $kits = Get-ItemPropertyValue 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots' KitsRoot10 -ErrorAction SilentlyContinue
    if (!$kits) { $kits = "${env:ProgramFiles(x86)}\Windows Kits\10" }
    $tool = Get-ChildItem -Path "$kits\bin\*\x64\rc.exe" -File -ErrorAction SilentlyContinue |
        Sort-Object { [version]$_.Directory.Parent.Name } -Descending | Select-Object -First 1
    if (!$tool) { throw '找不到 rc.exe，请用 Visual Studio Installer 安装 Windows 10 或 11 SDK。' }
    return $tool.FullName
}

function Build-Companion([string]$version, [string]$stage) {
    $compiler = Get-ResourceCompiler
    $numbers = $version.Replace('.', ',') + ',0,0'
    $rc = Join-Path $stage 'version.rc'
    $res = Join-Path $stage 'version.res'
    @"
1 VERSIONINFO
 FILEVERSION $numbers
 PRODUCTVERSION $numbers
 FILEOS 0x40004
 FILETYPE 1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "080404B0"
    BEGIN
      VALUE "FileDescription", "溪灯 · 游戏陪玩\0"
      VALUE "FileVersion", "$version\0"
      VALUE "InternalName", "companion\0"
      VALUE "OriginalFilename", "溪灯-$version.exe\0"
      VALUE "ProductName", "溪灯\0"
      VALUE "ProductVersion", "$version\0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0804, 1200
  END
END
"@ | Set-Content -LiteralPath $rc -Encoding Unicode
    & $compiler /nologo /fo $res $rc
    if ($LASTEXITCODE -ne 0) { throw '生成 Windows 版本信息失败。' }

    $env:XIDENG_VERSION = $version
    $binary = $null
    # Windows locks running executables. Keep Cargo's packaging output away
    # from target/release and reuse the dependency cache between packages.
    $packageTarget = Join-Path $root 'target\package-build'
    & cargo rustc --release --locked --target-dir $packageTarget --bin companion --message-format=json-render-diagnostics -- -C "link-arg=$res" |
        ForEach-Object {
            $item = $_ | ConvertFrom-Json
            if ($item.reason -eq 'compiler-artifact' -and $item.target.name -eq 'companion' -and $item.executable) {
                $binary = $item.executable
            }
        }
    if ($LASTEXITCODE -ne 0 -or !$binary) { throw 'Release 编译失败，未生成新版本。' }
    $staged = Join-Path $stage 'companion.exe'
    [IO.File]::Copy($binary, $staged)
    $info = [Diagnostics.FileVersionInfo]::GetVersionInfo($staged)
    $reported = & $staged --version | Out-String
    if ($LASTEXITCODE -ne 0 -or $reported.Trim() -ne "Xideng $version" -or
        $info.ProductVersion -ne $version -or $info.FileVersion -ne $version) {
        throw 'EXE 版本校验失败，未发布。'
    }
}

$lock = $null
$stage = $null
$oldVersion = $env:XIDENG_VERSION
$oldEncoding = [Console]::OutputEncoding
Push-Location -LiteralPath $root
try {
    [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
    if (!(Test-Path -LiteralPath '.git')) { throw '请在项目的 Git 工作目录中打包。' }
    $remotes = @(Invoke-ProjectGit remote get-url --push --all origin)
    if ($remotes.Count -ne 1 -or $remotes[0] -ne $expectedRemote) {
        throw 'Git 远端地址不匹配，已停止以免误传源码。'
    }
    $branch = Invoke-ProjectGit branch --show-current
    if (!$branch) { throw '请先切换到要提交的 Git 分支。' }
    $target = [IO.Directory]::CreateDirectory((Join-Path $root 'target')).FullName
    try {
        $lock = [IO.File]::Open((Join-Path $target 'package.lock'), 'OpenOrCreate', 'ReadWrite', 'None')
    } catch { throw '无法取得打包锁，请检查是否已有打包任务在运行。' }
    if (!$PushOnly) {
        $previous = if (Test-Path -LiteralPath 'VERSION') {
            (Get-Content -LiteralPath 'VERSION' -Raw -Encoding UTF8).Trim()
        } else { '0.0' }
        if ($previous -notmatch '^(\d{1,5})\.(\d{1,5})$') { throw 'VERSION 应为两段数字，例如 0.1。' }
        $major = [int]$Matches[1]
        $minor = [int]$Matches[2] + 1
        if ($minor -gt 65535) { $major++; $minor = 0 }
        if ($major -gt 65535) { throw '版本已超过 Windows 版本号范围。' }
        $version = "$major.$minor"
        $dist = [IO.Directory]::CreateDirectory((Join-Path $root 'dist')).FullName
        $file = Join-Path $dist "溪灯-$version.exe"
        if (Test-Path -LiteralPath $file) { throw "已存在 $file，请检查 VERSION，旧包不会被覆盖。" }
        $stage = [IO.Directory]::CreateDirectory((Join-Path $target ("pack-" + [guid]::NewGuid().ToString('N')))).FullName
        Write-Host "[1/3] 编译并校验溪灯 $version"
        Build-Companion $version $stage
        $versionFile = Join-Path $root 'VERSION'
        [IO.File]::WriteAllText((Join-Path $stage 'VERSION'), "$version`n", [Text.Encoding]::ASCII)
        [IO.File]::Move((Join-Path $stage 'companion.exe'), $file)
        try {
            Move-Item -LiteralPath (Join-Path $stage 'VERSION') -Destination $versionFile -Force
        } catch {
            [IO.File]::Move($file, (Join-Path $stage 'companion.exe'))
            throw
        }
        Write-Host "已生成 $file" -ForegroundColor Green
        Write-Host "[2/3] 提交源码和版本号"
        $include = $sources | ForEach-Object { ":(top,glob)$_" }
        Invoke-ProjectGit add -A -- @include
        Invoke-ProjectGit commit --only -m "build: Xideng $version" -- @include
    }
    Write-Host "[3/3] 推送源码到 GitHub · $branch"
    Send-ProjectCode
    Write-Host '完成。仅源码和构建所需文件已推送。' -ForegroundColor Green
} catch {
    Write-Host "失败。$($_.Exception.Message)" -ForegroundColor Red
    exit 1
} finally {
    if ($stage) {
        foreach ($name in @('version.rc', 'version.res', 'companion.exe', 'VERSION')) {
            [IO.File]::Delete((Join-Path $stage $name))
        }
        [IO.Directory]::Delete($stage)
    }
    if ($lock) { $lock.Dispose() }
    $env:XIDENG_VERSION = $oldVersion
    [Console]::OutputEncoding = $oldEncoding
    Pop-Location
}
