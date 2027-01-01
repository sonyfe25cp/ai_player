# Private CPython and venv, no administrator privileges or PATH changes.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$roleArgs = @($args)
$lock = $null
$stage = $null
try {
    if (-not [Environment]::Is64BitOperatingSystem -or $env:PROCESSOR_ARCHITECTURE -eq 'ARM64') {
        throw '需要 x64 Windows 10 或 11。'
    }
    if (-not $roleArgs.Count) {
        Write-Host '溪灯 · 本地角色语音  |  安装会下载模型，随后启动并试合成。'
        Write-Host '1  甘雨（约 175 MB，CPU）'
        Write-Host '2  鲸鱼娘（约 2.7 GB，Q4）'
        Write-Host '3  两个角色（约 2.9 GB，Q4）'
        Write-Host '4  两个角色（约 3.9 GB，Q8，建议 8 GB 以上显存）'
        Write-Host '5  启动已安装角色     6  停止服务     7  合成自检     0  退出'
        Write-Host '仅供个人非商业研究。请先阅读 README.md 中的来源与许可，确认有权使用后再安装。'
        Write-Host '鲸鱼娘使用本机 Breeze CLI，合成期间台词可能在本机进程参数中可见。'
        switch (Read-Host '请选择') {
            '1' { $roleArgs = @('install', 'ganyu') }
            '2' { $roleArgs = @('install', 'jingjing') }
            '3' { $roleArgs = @('install', 'both') }
            '4' { $roleArgs = @('install', 'both', '--variant', 'q8') }
            '5' { $roleArgs = @('start') }
            '6' { $roleArgs = @('stop') }
            '7' { $roleArgs = @('test') }
            '0' { exit 0 }
            default { throw '无效选项。' }
        }
    }

    $homeDir = Join-Path $env:LOCALAPPDATA 'Xideng\roles-v1'
    $base = Join-Path $homeDir 'python-3.14.11'
    $venv = Join-Path $homeDir 'venv'
    $python = Join-Path $venv 'Scripts\python.exe'
    $install = $roleArgs[0] -eq 'install'
    if (-not $install -and -not [IO.File]::Exists($python)) {
        throw '尚未安装本地角色。请双击 roles.cmd，选择 1 至 4 安装。'
    }
    [void][IO.Directory]::CreateDirectory($homeDir)
    foreach ($dir in @($homeDir, $base, $venv)) {
        if ([IO.Directory]::Exists($dir) -and
            ((Get-Item -LiteralPath $dir -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "拒绝使用链接目录 $dir"
        }
    }
    $lock = [IO.File]::Open((Join-Path $homeDir 'manager.lock'), 'OpenOrCreate', 'ReadWrite', 'None')
    if ($install -and -not [IO.Directory]::Exists($base)) {
        Write-Host '准备独立 Python 3.14.11 环境…'
        $stage = Join-Path $homeDir ('.setup-' + [Guid]::NewGuid().ToString('N'))
        [void][IO.Directory]::CreateDirectory($stage)
        $zip = Join-Path $stage 'python.zip'
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        Invoke-WebRequest -UseBasicParsing -TimeoutSec 120 -MaximumRedirection 0 -OutFile $zip -Uri 'https://api.nuget.org/v3-flatcontainer/python/3.14.11/python.3.14.11.nupkg'
        if ((Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash -ne '8a4fa1ea5416120d30b6488ac4757cd0ccca3f132e3b7da22d696ccad30090ae') {
            throw 'Python 安装包校验失败。'
        }
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $unpack = Join-Path $stage 'unpack'
        [IO.Compression.ZipFile]::ExtractToDirectory($zip, $unpack)
        [IO.Directory]::Move((Join-Path $unpack 'tools'), $base)
    }
    $interpreter = Join-Path $base 'python.exe'
    if ((Get-FileHash -LiteralPath $interpreter -Algorithm SHA256).Hash -ne 'fc50e7da042c5afdf66de615ddeb8aeea12bbfe098edd81b82340dbd9d8d0da6') {
        throw '独立 Python 校验失败。请按 README.md 中的修复步骤操作。'
    }
    $ready = Join-Path $venv '.xideng-venv'
    if ($install -and -not [IO.File]::Exists($ready)) {
        & $interpreter -I -B -X utf8 -m venv $venv
        if ($LASTEXITCODE -ne 0) { throw '创建独立 venv 失败。' }
        [IO.File]::WriteAllText($ready, '3.14.11')
    }
    if (-not [IO.File]::Exists($ready) -or
        (Get-FileHash -LiteralPath $python -Algorithm SHA256).Hash -ne '9d38d143831e48f7754065dcacda1569310481ae8194c41bf11e56309e3c62a7') {
        throw '虚拟环境不完整或校验失败，请按 README.md 修复。'
    }
    & $python -I -B -X utf8 (Join-Path $PSScriptRoot 'roles.py') @roleArgs
    exit $LASTEXITCODE
} catch {
    Write-Host ('操作失败。' + $_.Exception.Message) -ForegroundColor Red
    exit 1
} finally {
    if ($lock) { $lock.Dispose() }
    if ($stage -and [IO.Directory]::Exists($stage)) {
        Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
    }
}
