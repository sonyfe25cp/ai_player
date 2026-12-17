# Windows PowerShell 5.1 / PowerShell 7
param([string]$SourceDir)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$engine = 'qwen-tts-0.1.0-windows-x64-vulkan'
$github = 'https://github.com/fr4j4/qwen-tts-cpp-server/releases/download/v0.1.0'
$models = 'https://huggingface.co/Serveurperso/Qwen3-TTS-GGUF/resolve/main'
$assets = @(
    @{ Name = "$engine.zip"; Size = 14300209; Base = $github
       Hash = '6e42b4f8e38ffa9be5c33e2046db8ecad3a5c395a6191c928555fc63275ef0c3' }
    @{ Name = 'qwen-tokenizer-12hz-Q8_0.gguf'; Size = 291150624; Base = $models
       Hash = '1883beeed99348fc35e23dd225e9082f93f6f8c109330a33d935baa8acdbfd94' }
    @{ Name = 'qwen-talker-1.7b-customvoice-Q4_K_M.gguf'; Size = 1182631296; Base = $models
       Hash = 'cc328834a631bc08bf9f43e62fa23f8a1383d9b429864ce6690cfb172077fc4a' }
)

function Test-VoicePack([string]$folder) {
    $sizes = @{
        'qwen-tts.exe' = 295424; 'ggml.dll' = 61440; 'ggml-base.dll' = 671744
        'ggml-vulkan.dll' = 33373696; 'ggml-cpu-x64.dll' = 784384
        'LICENSE' = 11475; 'README.txt' = 839
    }
    foreach ($asset in $assets[1,2]) { $sizes[$asset.Name] = $asset.Size }
    foreach ($name in $sizes.Keys) {
        $file = [IO.FileInfo]::new((Join-Path $folder $name))
        if (!$file.Exists -or $file.Length -ne $sizes[$name]) { return $false }
    }
    return $true
}

# Queue concurrent requests but append only contiguous, validated
# ranges. Failed and interrupted downloads can resume from the last good byte.
function Receive-VoiceAsset($asset, [string]$path) {
    $uri = "$($asset.Base)/$($asset.Name)"
    for ($attempt = 1; $attempt -le 4; $attempt++) {
        $handler = [Net.Http.HttpClientHandler]::new()
        $handler.Proxy = [Net.WebRequest]::GetSystemWebProxy()
        $client = [Net.Http.HttpClient]::new($handler)
        $client.DefaultRequestHeaders.UserAgent.ParseAdd('Xideng/1.0')
        $client.Timeout = [TimeSpan]::FromMinutes(4)
        $client.MaxResponseContentBufferSize = 16MB
        $file = [IO.File]::Open($path, 'OpenOrCreate', 'Write', 'None')
        try {
            if ($file.Length -gt $asset.Size) { $file.SetLength(0) }
            $file.Position = $file.Length
            $next = $file.Position
            $queue = [Collections.Queue]::new()
            while ($file.Position -lt $asset.Size) {
                while ($queue.Count -lt 8 -and $next -lt $asset.Size) {
                    $end = [Math]::Min([long]$asset.Size, $next + 16MB) - 1
                    $req = [Net.Http.HttpRequestMessage]::new([Net.Http.HttpMethod]::Get, $uri)
                    if ($asset.Size -gt 16MB -or $next) {
                        $req.Headers.Range = [Net.Http.Headers.RangeHeaderValue]::new($next, $end)
                    }
                    $queue.Enqueue(@{ Task = $client.SendAsync($req); End = $end })
                    $next = $end + 1
                }
                $job = $queue.Dequeue()
                $response = $job.Task.GetAwaiter().GetResult()
                try {
                    $range = $response.Content.Headers.ContentRange
                    $full = $file.Position -eq 0 -and $job.End + 1 -eq $asset.Size
                    if ([int]$response.StatusCode -eq 206) {
                        if ($range.From -ne $file.Position -or $range.To -ne $job.End -or
                            $range.Length -ne $asset.Size) { throw '分段范围不匹配。' }
                    } elseif (!$full -or [int]$response.StatusCode -ne 200) {
                        throw "下载失败（HTTP $([int]$response.StatusCode)）。"
                    }
                    $bytes = $response.Content.ReadAsByteArrayAsync().GetAwaiter().GetResult()
                    if ($file.Position + $bytes.Length -ne $job.End + 1) { throw '分段大小不匹配。' }
                    $file.Write($bytes, 0, $bytes.Length)
                    Write-Output ('  {0:P0}  {1:N0} / {2:N0} MiB' -f ($file.Position / $asset.Size), ($file.Position / 1MB), ($asset.Size / 1MB))
                } finally { $response.Dispose() }
            }
            return
        } catch {
            if ($attempt -eq 4) { throw "无法从 $($asset.Base) 下载，已保留进度，请检查网络后重试。" }
            Write-Output '连接中断，正在续传…'
            Start-Sleep -Seconds $attempt
        } finally {
            $file.Dispose()
            $client.Dispose()
        }
    }
}

$work = $null
$lock = $null
try {
    if (![IO.Path]::IsPathRooted($env:LOCALAPPDATA)) { throw '找不到本机应用数据目录。' }
    $root = [IO.Directory]::CreateDirectory((Join-Path $env:LOCALAPPDATA 'Xideng')).FullName
    $target = Join-Path $root 'qwen3-tts-v1'
    if (Test-VoicePack $target) { Write-Output '离线音色包已安装。'; exit 0 }
    if (Test-Path -LiteralPath $target) { throw "音色目录不完整，请移走原目录后重试。$target" }
    $tar = Join-Path $env:WINDIR 'System32\tar.exe'
    if (!(Test-Path -LiteralPath $tar -PathType Leaf)) { throw '找不到 Windows 自带的 tar.exe。' }
    $token = 'voices-' + [guid]::NewGuid().ToString('N')
    $work = (New-Item -ItemType Directory -Path (Join-Path $root $token)).FullName
    $pack = [IO.Directory]::CreateDirectory((Join-Path $work 'pack')).FullName
    if ($SourceDir) {
        $SourceDir = (Resolve-Path -LiteralPath $SourceDir).Path
        $cache = $work
    } else {
        Add-Type -AssemblyName System.Net.Http
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        [Net.ServicePointManager]::DefaultConnectionLimit = 8
        $cache = [IO.Directory]::CreateDirectory((Join-Path $root 'qwen3-tts-v1.downloads')).FullName
        try { $lock = [IO.File]::Open((Join-Path $cache 'install.lock'), 'OpenOrCreate', 'Write', 'None') }
        catch { throw '音色包下载目录正忙，请稍后重试。' }
    }

    foreach ($asset in $assets) {
        $path = Join-Path $cache ($asset.Name + '.part')
        if ($SourceDir) {
            $source = Join-Path $SourceDir $asset.Name
            if ($asset.Base -eq $github -and ![IO.File]::Exists($source)) {
                $source = Join-Path $SourceDir 'qwen.zip'
            }
            Write-Output "复制并校验 $($asset.Name)…"
            [IO.File]::Copy($source, $path)
        } else {
            Write-Output "下载并校验 $($asset.Name)…"
            Receive-VoiceAsset $asset $path
        }
        if ((Get-Item -LiteralPath $path).Length -ne $asset.Size -or
            (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $asset.Hash) {
            Remove-Item -LiteralPath $path
            throw "$($asset.Name) 校验失败，已取消安装。"
        }
    }

    Write-Output '解压并安装 Qwen3 离线音色…'
    $zip = Join-Path $cache ($assets[0].Name + '.part')
    & $tar -xf $zip -C $pack --strip-components=1 "$engine/qwen-tts.exe" "$engine/ggml*.dll" "$engine/LICENSE" "$engine/README.txt"
    if ($LASTEXITCODE) { throw '语音引擎解压失败。' }
    foreach ($asset in $assets[1,2]) {
        [IO.File]::Move((Join-Path $cache ($asset.Name + '.part')), (Join-Path $pack $asset.Name))
    }
    if (!(Test-VoicePack $pack)) { throw '离线音色包不完整。' }
    [IO.Directory]::Move($pack, $target)
    Remove-Item -LiteralPath $zip
    Write-Output "离线音色包已安装到 $target"
} catch {
    Write-Output "安装失败。$($_.Exception.Message)"
    exit 1
} finally {
    if ($lock) { $lock.Dispose() }
    if ($work) {
        $dir = Get-Item -LiteralPath $work -Force
        if ($dir.Parent.FullName -eq $root -and $dir.Name -eq $token -and
            !($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            Remove-Item -LiteralPath $dir.FullName -Recurse -Force
        }
    }
}
