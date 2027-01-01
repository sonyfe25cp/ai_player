# Windows PowerShell 5.1 / PowerShell 7
[CmdletBinding(DefaultParameterSetName = 'Release')]
param(
    [Parameter(Mandatory, ParameterSetName = 'Push')]
    [switch]$PushOnly,
    [Parameter(Mandatory, ParameterSetName = 'Local')]
    [switch]$LocalOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$expectedRemote = 'https://github.com/sonyfe25cp/ai_player.git'
# Ship only the installer, service code and fixed voice descriptions.
# Never copy a downloaded model, voice sample, user profile, or virtualenv.
$roleScripts = @(
    'scripts/windows-roles/roles.cmd', 'scripts/windows-roles/roles.ps1',
    'scripts/windows-roles/roles.py', 'scripts/windows-roles/assets.py',
    'scripts/windows-roles/requirements.txt', 'scripts/windows-roles/README.md',
    'scripts/jingjing/server.py', 'scripts/jingjing/ganyu.py'
)
$roleFiles = $roleScripts + @(
    'data/voice-packs.json', 'data/examples/ganyu-voices.json', 'data/examples/jingjing-voices.json'
)
$studyScenarios = @('quest', 'farming', 'battleground')
$sources = @(
    '.gitignore', 'Cargo.toml', 'Cargo.lock', 'LICENSE-sonora', 'VERSION', '打包.cmd',
    'README.md', 'CHANGELOG.md', 'docs/index.html', 'docs/roadmap.md', 'docs/quality.md',
    'docs/authorized-sandbox.md', 'docs/continuity-benchmark.md', 'docs/game-adapters.md',
    'docs/knowledge-api.md', 'docs/release-readiness.md', 'docs/timeline.md', 'docs/video-study.md',
    'docs/commit-log.md', '.github/workflows/quality.yml', 'scripts/check-coverage.py', 'scripts/test_check_coverage.py',
    'scripts/package.ps1', 'scripts/install-voices.ps1', 'scripts/install-edge-voices.ps1',
    'scripts/install-sensevoice.ps1', 'scripts/install-speaker.ps1',
    'agent/*.mjs', 'agent/package.json', 'agent/package-lock.json', 'agent/LICENSE-pi',
    'games/wow-forever/skills/**/SKILL.md', 'games/wow-forever/replays/*.json', 'games/wow-forever/README.md',
    'games/wow-forever/CLI.md', 'games/wow-forever/examples/careful-turn-in/SKILL.md',
    'docs/voice-packs.md', 'data/voice-packs.json', 'examples/voice-check.rs',
    'scripts/windows-roles/test_roles.py',
    'data/forever.json', 'data/examples/*.json', 'src/**/*.rs', 'tests/**/*.rs'
) + $roleScripts + @($studyScenarios | ForEach-Object { "games/wow-forever/study/$_.json" })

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

function Test-NodeLicense([string]$path) {
    if (![IO.File]::Exists($path)) { return $false }
    $text = [IO.File]::ReadAllText($path)
    # The official LICENSE also contains the bundled dependency notices.
    return ($text.Length -gt 10000 -and $text.Contains('Node.js is licensed') -and
        $text.Contains('Copyright Node.js contributors') -and $text.Contains('Permission is hereby granted'))
}

function Copy-NodeLicense([string]$nodeDir, [string]$tag, [string]$destination) {
    $cache = Join-Path $root "target\node-$tag-LICENSE.txt"
    foreach ($path in @((Join-Path $nodeDir 'LICENSE'), (Join-Path $nodeDir 'LICENSE.txt'), $cache)) {
        if (Test-NodeLicense $path) {
            [IO.File]::Copy($path, $destination)
            return
        }
    }
    # The Windows MSI may not install the complete license next to node.exe.
    $url = "https://raw.githubusercontent.com/nodejs/node/$tag/LICENSE"
    Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $destination -TimeoutSec 30
    if (!(Test-NodeLicense $destination)) { throw "Node.js $tag 许可证不完整，未发布。" }
    [IO.File]::Copy($destination, $cache, $true)
}

function Build-PiRuntime([string]$stage) {
    $node = (Get-Command node.exe -CommandType Application | Select-Object -First 1).Source
    $tag = & $node --version
    if ($LASTEXITCODE -ne 0 -or $tag -notmatch '^v\d+\.\d+\.\d+$' -or
        [version]$tag.Substring(1) -lt [version]'22.19.0') {
        throw '打包 Pi 需要 Node.js 22.19.0 或更高的稳定版本。'
    }
    $agent = Join-Path $root 'agent'
    Push-Location -LiteralPath $agent
    try {
        & npm.cmd ci --ignore-scripts
        if ($LASTEXITCODE -ne 0) { throw '安装 Pi 锁定依赖失败。' }
        & npm.cmd run build
        if ($LASTEXITCODE -ne 0) { throw '构建 Pi 运行包失败。' }
        & npm.cmd test
        if ($LASTEXITCODE -ne 0) { throw 'Pi 测试未通过。' }
    } finally {
        Pop-Location
    }
    $bundle = [IO.Directory]::CreateDirectory((Join-Path $stage 'pi')).FullName
    foreach ($name in @('worker.cjs', 'NOTICE.txt')) {
        $source = Join-Path $agent "build\$name"
        if ((Get-Item -LiteralPath $source).Length -eq 0) { throw "Pi 构建产物为空：$name" }
        [IO.File]::Copy($source, (Join-Path $bundle $name))
    }
    $sonora = [IO.File]::ReadAllText((Join-Path $root 'LICENSE-sonora'))
    [IO.File]::AppendAllText((Join-Path $bundle 'NOTICE.txt'), "`nSonora / WebRTC`n$sonora")
    $stagedNode = Join-Path $bundle 'node.exe'
    [IO.File]::Copy($node, $stagedNode)
    Copy-NodeLicense (Split-Path -Parent $node) $tag (Join-Path $bundle 'LICENSE-node.txt')
    & $stagedNode --check (Join-Path $bundle 'worker.cjs')
    if ($LASTEXITCODE -ne 0) { throw 'Pi 运行包语法校验失败。' }
}

function Copy-WowSkillKit([string]$bundle) {
    $source = Join-Path $root 'games\wow-forever'
    $cli = Join-Path $bundle 'wow.exe'
    $example = 'examples\careful-turn-in\SKILL.md'
    foreach ($name in @('CLI.md', $example)) {
        $file = Join-Path $source $name
        if ((Get-Item -LiteralPath $file).Length -eq 0) { throw "Skill 开发资料为空，无法打包 $name。" }
        $dest = Join-Path $bundle $name
        $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($dest))
        [IO.File]::Copy($file, $dest)
    }
    # Check the installed paths and the actual binary that will ship together.
    $check = & $cli skill check (Join-Path $bundle $example) | Out-String | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or !$check.valid -or $check.name -cne 'careful-turn-in' -or
        $check.target -cne 'turn-in-quest') {
        throw '交任务 Skill 示例校验失败。'
    }
    $cases = [IO.Directory]::CreateDirectory((Join-Path $bundle 'replays')).FullName
    $files = Get-ChildItem -LiteralPath (Join-Path $source 'replays') -File -Filter '*.json'
    foreach ($file in $files) {
        $dest = Join-Path $cases $file.Name
        [IO.File]::Copy($file.FullName, $dest)
        & $cli verify $dest | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "游戏回放校验失败，文件为 $($file.Name)。" }
    }
    if (![IO.File]::Exists((Join-Path $cases '01-turn-in-quest.json'))) { throw '缺少交任务回放。' }
}

function Remove-StagedWowSkillKit([string]$bundle) {
    # A copy or validation may have stopped partway through the kit.
    [IO.File]::Delete((Join-Path $bundle 'CLI.md'))
    $example = Join-Path $bundle 'examples\careful-turn-in\SKILL.md'
    if ([IO.File]::Exists($example)) { [IO.File]::Delete($example) }
    $cases = Join-Path $bundle 'replays'
    if ([IO.Directory]::Exists($cases)) {
        foreach ($path in [IO.Directory]::GetFiles($cases, '*.json')) { [IO.File]::Delete($path) }
    }
    foreach ($dir in @('examples\careful-turn-in', 'examples', 'replays')) {
        $path = Join-Path $bundle $dir
        if ([IO.Directory]::Exists($path)) { [IO.Directory]::Delete($path) }
    }
}

function Copy-RoleSetup([string]$bundle) {
    foreach ($name in $roleFiles) {
        $path = Join-Path $root $name
        $file = Get-Item -LiteralPath $path -Force
        if ($file.Length -eq 0 -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "角色语音安装文件为空或为链接：$name"
        }
        $dest = Join-Path $bundle $name
        $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($dest))
        [IO.File]::Copy($path, $dest)
    }
}

function Remove-StagedRoleSetup([string]$bundle) {
    foreach ($name in $roleFiles) {
        $path = Join-Path $bundle $name
        if ([IO.File]::Exists($path)) { [IO.File]::Delete($path) }
    }
    foreach ($name in @('scripts/windows-roles', 'scripts/jingjing', 'scripts', 'data/examples', 'data')) {
        $path = Join-Path $bundle $name
        if ([IO.Directory]::Exists($path)) { [IO.Directory]::Delete($path) }
    }
}

function Copy-WowStudyKit([string]$bundle) {
    $cli = Join-Path $bundle 'wow.exe'
    $profiles = & $cli study-profiles | Out-String | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or $profiles.mode -cne 'read_only' -or
        $profiles.profiles.Count -ne 9 -or $profiles.scenarios.Count -ne $studyScenarios.Count) {
        throw '视频学习主题校验失败。'
    }

    [IO.File]::Copy((Join-Path $root 'docs\video-study.md'), (Join-Path $bundle 'video-study.md'))
    $study = [IO.Directory]::CreateDirectory((Join-Path $bundle 'study')).FullName
    foreach ($scenario in $studyScenarios) {
        $name = "$scenario.json"
        $dest = Join-Path $study $name
        [IO.File]::Copy((Join-Path $root "games\wow-forever\study\$name"), $dest)
        $report = & $cli study-replay $dest | Out-String | ConvertFrom-Json
        if ($LASTEXITCODE -ne 0 -or $report.scenario -cne $scenario -or
            $report.observed_outcomes -ne 1 -or $report.rejected_samples -ne 0 -or
            $report.input_dispatch -cne $false) {
            throw "会话复盘样例校验失败：$scenario"
        }
    }
}

function Copy-ReleaseTools([string]$build, [string]$bundle) {
    foreach ($name in @('wow.exe', 'xideng-arena.exe', 'recognition-server.exe')) {
        $binary = Join-Path $build $name
        if ((Get-Item -LiteralPath $binary).Length -eq 0) { throw "工具产物为空：$name" }
        [IO.File]::Copy($binary, (Join-Path $bundle $name))
    }
    Copy-WowSkillKit $bundle
    Copy-RoleSetup $bundle
    Copy-WowStudyKit $bundle

    # The portable knowledge directory is resolved relative to recognition-server.exe.
    $knowledge = [IO.Directory]::CreateDirectory((Join-Path $bundle 'knowledge')).FullName
    [IO.File]::Copy((Join-Path $root 'data\examples\cloud-harbor.json'), (Join-Path $knowledge 'cloud-harbor.json'))

    $arena = Join-Path $bundle 'xideng-arena.exe'
    foreach ($scenario in @('capture-provenance', 'authorized-sandbox', 'long-session',
            'study-five-hour', 'sandbox-long-sequence')) {
        & $arena $scenario | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "离线竞技场校验失败：$scenario" }
    }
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
    & cargo build --release --locked --target-dir $packageTarget --bin wow --bin xideng-arena --bin recognition-server
    if ($LASTEXITCODE -ne 0) { throw '离线游戏工具编译失败。' }
    Copy-ReleaseTools (Join-Path $packageTarget 'release') (Join-Path $stage 'pi')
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
    if (!$LocalOnly) {
        $remotes = @(Invoke-ProjectGit remote get-url --push --all origin)
        if ($remotes.Count -ne 1 -or $remotes[0] -ne $expectedRemote) {
            throw 'Git 远端地址不匹配，已停止以免误传源码。'
        }
        $branch = Invoke-ProjectGit branch --show-current
        if (!$branch) { throw '请先切换到要提交的 Git 分支。' }
    }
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
        $output = if ($LocalOnly) { "dist\local-$version" } else { 'dist' }
        $dist = [IO.Directory]::CreateDirectory((Join-Path $root $output)).FullName
        $file = Join-Path $dist "溪灯-$version.exe"
        $runtime = Join-Path $dist "pi-$version"
        $launcherName = if ($LocalOnly) { '角色语音.cmd' } else { "角色语音-$version.cmd" }
        $launcher = Join-Path $dist $launcherName
        if ((Test-Path -LiteralPath $file) -or (Test-Path -LiteralPath $runtime) -or (Test-Path -LiteralPath $launcher)) {
            throw "溪灯 $version 的程序、语音入口或 Pi 目录已存在，旧包不会被覆盖。"
        }
        $stage = [IO.Directory]::CreateDirectory((Join-Path $target ("pack-" + [guid]::NewGuid().ToString('N')))).FullName
        Write-Host "构建并测试 Pi，编译并校验溪灯 $version"
        Build-PiRuntime $stage
        Build-Companion $version $stage
        $stagedRuntime = Join-Path $stage 'pi'
        $stagedLauncher = Join-Path $stage 'roles.cmd'
        $command = "@echo off`r`n`"%~dp0pi-$version\scripts\windows-roles\roles.cmd`" %*`r`n"
        [IO.File]::WriteAllText($stagedLauncher, $command, [Text.Encoding]::ASCII)
        if ([IO.Path]::GetDirectoryName([IO.Path]::GetFullPath($stagedRuntime)) -ne $stage -or
            [IO.Path]::GetDirectoryName([IO.Path]::GetFullPath($runtime)) -ne $dist) {
            throw 'Pi 运行包路径超出预期目录。'
        }
        [IO.Directory]::Move($stagedRuntime, $runtime)
        $movedLauncher = $false
        try {
            [IO.File]::Move($stagedLauncher, $launcher)
            $movedLauncher = $true
            [IO.File]::Move((Join-Path $stage 'companion.exe'), $file)
            if (!$LocalOnly) {
                try {
                    $versionFile = Join-Path $root 'VERSION'
                    [IO.File]::WriteAllText((Join-Path $stage 'VERSION'), "$version`n", [Text.Encoding]::ASCII)
                    Move-Item -LiteralPath (Join-Path $stage 'VERSION') -Destination $versionFile -Force
                } catch {
                    [IO.File]::Move($file, (Join-Path $stage 'companion.exe'))
                    throw
                }
            }
        } catch {
            if ($movedLauncher) { [IO.File]::Move($launcher, $stagedLauncher) }
            [IO.Directory]::Move($runtime, $stagedRuntime)
            throw
        }
        Write-Host "已生成 $file、$runtime 和 $launcher，分发时请保留三者。" -ForegroundColor Green
        if ($LocalOnly) { return }
        Write-Host "提交源码和版本号"
        $include = $sources | ForEach-Object { ":(top,glob)$_" }
        Invoke-ProjectGit add -A -- @include
        Invoke-ProjectGit commit --only -m "build: Xideng $version" -- @include
    }
    Write-Host "推送源码到 GitHub · $branch"
    Send-ProjectCode
    Write-Host '完成。仅源码和构建所需文件已推送。' -ForegroundColor Green
} catch {
    Write-Host "失败。$($_.Exception.Message)" -ForegroundColor Red
    exit 1
} finally {
    if ($stage) {
        $bundle = Join-Path $stage 'pi'
        if ([IO.Directory]::Exists($bundle)) {
            Remove-StagedWowSkillKit $bundle
            Remove-StagedRoleSetup $bundle
            [IO.File]::Delete((Join-Path $bundle 'video-study.md'))
            $study = Join-Path $bundle 'study'
            if ([IO.Directory]::Exists($study)) {
                foreach ($scenario in $studyScenarios) {
                    [IO.File]::Delete((Join-Path $study "$scenario.json"))
                }
                [IO.Directory]::Delete($study)
            }
            foreach ($name in @('node.exe', 'worker.cjs', 'NOTICE.txt', 'LICENSE-node.txt', 'wow.exe',
                    'xideng-arena.exe', 'recognition-server.exe')) {
                [IO.File]::Delete((Join-Path $bundle $name))
            }
            $knowledge = Join-Path $bundle 'knowledge'
            if ([IO.Directory]::Exists($knowledge)) {
                [IO.File]::Delete((Join-Path $knowledge 'cloud-harbor.json'))
                [IO.Directory]::Delete($knowledge)
            }
            [IO.Directory]::Delete($bundle)
        }
        foreach ($name in @('version.rc', 'version.res', 'companion.exe', 'roles.cmd', 'VERSION')) {
            [IO.File]::Delete((Join-Path $stage $name))
        }
        [IO.Directory]::Delete($stage)
    }
    if ($lock) { $lock.Dispose() }
    $env:XIDENG_VERSION = $oldVersion
    [Console]::OutputEncoding = $oldEncoding
    Pop-Location
}
