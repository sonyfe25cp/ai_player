# SenseVoiceSmall (iic), sherpa-onnx export by csukuangfj / k2-fsa, 2024-07-17.
# Pin both files to the same upstream commit. The weights use the FunASR model license.
# https://huggingface.co/csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$source = 'https://huggingface.co/csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17/resolve/2365baeacb507f821a0c8120fcee3d484dba7a07'
$files = @(
    @{ Name = 'tokens.txt'; Size = 315894; Hash = 'f449eb28dc567533d7fa59be34e2abca8784f771850c78a47fb731a31429a1dc' }
    @{ Name = 'model.int8.onnx'; Size = 239233841; Hash = 'c71f0ce00bec95b07744e116345e33d8cbbe08cef896382cf907bf4b51a2cd51' }
)
$stage = $null

function Test-SenseVoiceFile([string]$path, $item) {
    return [IO.File]::Exists($path) -and
        (Get-Item -LiteralPath $path -Force).Length -eq $item.Size -and
        (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -eq $item.Hash
}

function Save-SenseVoiceFile([string]$path, $item) {
    $name = $item.Name
    $buffer = [byte[]]::new(131072)
    for ($attempt = 1; $attempt -le 3; $attempt++) {
        try {
            $request = [Net.HttpWebRequest]::CreateHttp("$source/$name")
            $request.Proxy = [Net.WebRequest]::GetSystemWebProxy()
            $request.Timeout = $request.ReadWriteTimeout = 45000
            $offset = if ([IO.File]::Exists($path)) { (Get-Item -LiteralPath $path).Length } else { 0 }
            if ($offset -gt 0 -and $offset -lt $item.Size) { $request.AddRange([long]$offset) }
            $response = $request.GetResponse()
            try {
                if ($response.ResponseUri.Scheme -ne 'https') { throw '需要 HTTPS 下载。' }
                if ([int]$response.StatusCode -eq 200) {
                    $offset = 0
                } elseif ([int]$response.StatusCode -ne 206 -or
                          $response.Headers['Content-Range'] -notlike "bytes $offset-*") {
                    throw '服务器返回了错误的字节范围。'
                }
                $inputStream = $response.GetResponseStream()
                $outputStream = [IO.File]::Open($path, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::Write)
                try {
                    $outputStream.SetLength($offset)
                    $outputStream.Position = $offset
                    $next = 0
                    while (($read = $inputStream.Read($buffer, 0, $buffer.Length)) -gt 0) {
                        if ($outputStream.Position + $read -gt $item.Size) { throw '下载文件过大。' }
                        $outputStream.Write($buffer, 0, $read)
                        if ($outputStream.Position -ge $next) {
                            $percent = [Math]::Floor(100 * $outputStream.Position / $item.Size)
                            Write-Output "正在下载 $name · $percent%"
                            $next = $outputStream.Position + 4MB
                        }
                    }
                } finally { $outputStream.Dispose() }
            } finally { $response.Dispose() }
            if (Test-SenseVoiceFile $path $item) { return }
            if ((Get-Item -LiteralPath $path).Length -ge $item.Size) {
                Remove-Item -LiteralPath $path -Force
                throw 'SHA-256 校验失败。'
            }
            throw '文件下载不完整。'
        } catch {
            if ($attempt -eq 3) { throw "$name 下载或校验失败，请检查网络或系统代理。" }
            Write-Output "正在重试下载 $name…"
            Start-Sleep -Seconds $attempt
        }
    }
}

try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    $root = [IO.Path]::GetFullPath((Join-Path $env:LOCALAPPDATA 'Xideng'))
    $target = Join-Path $root 'sensevoice-v1'
    [void][IO.Directory]::CreateDirectory($target)
    if ((Get-Item -LiteralPath $target -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw '安装目录为链接，已停止安装。'
    }
    $stage = Join-Path $root ('.sensevoice-install-' + [Guid]::NewGuid().ToString('N'))
    [void][IO.Directory]::CreateDirectory($stage)
    foreach ($item in $files) {
        $dest = Join-Path $target $item.Name
        if (Test-SenseVoiceFile $dest $item) { continue }
        Write-Output "正在获取并校验 $($item.Name)…"
        Save-SenseVoiceFile (Join-Path $stage $item.Name) $item
    }

    # Publish only after all downloads pass. Never replace a valid file, including
    # a copy installed by a concurrent invocation while this one was downloading.
    foreach ($item in $files) {
        $path = Join-Path $stage $item.Name
        if (-not [IO.File]::Exists($path)) { continue }
        $dest = Join-Path $target $item.Name
        if ([IO.File]::Exists($dest)) {
            if (Test-SenseVoiceFile $dest $item) { continue }
            if ((Get-Item -LiteralPath $dest -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw '目标文件为链接，已停止安装。'
            }
            [IO.File]::Replace($path, $dest, "$path.previous")
        } else {
            [IO.File]::Move($path, $dest)
        }
    }
    Write-Output 'SenseVoice 本地识别模型已就绪。'
} catch {
    Write-Output ('安装失败。' + $_.Exception.Message)
    exit 1
} finally {
    if ($stage -and [IO.Path]::GetDirectoryName($stage) -eq $root -and
        [IO.Path]::GetFileName($stage) -match '^\.sensevoice-install-[0-9a-f]{32}$') {
        Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
    }
}
