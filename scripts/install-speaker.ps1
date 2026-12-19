# 3D-Speaker CAM++ (iic/speech_campplus_sv_zh_en_16k-common_advanced).
# Pin the sherpa-onnx export by release asset size and SHA-256.
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$url = 'https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx'
$size = 28281165
$hash = '53cab20ba8f2eb2f6e2d89ecc18e88ef3222169b61b4419cbc13666744a4574b'

function Test-SpeakerModel([string]$path) {
    if (-not [IO.File]::Exists($path)) { return $false }
    $file = [IO.File]::OpenRead($path)
    try {
        if ($file.Length -ne $size) { return $false }
        $sha = [Security.Cryptography.SHA256]::Create()
        try {
            return [BitConverter]::ToString($sha.ComputeHash($file)).Replace('-', '') -eq $hash
        } finally { $sha.Dispose() }
    } finally { $file.Dispose() }
}

function Save-SpeakerModel([string]$path) {
    $request = [Net.HttpWebRequest]::CreateHttp($url)
    $request.Proxy = [Net.WebRequest]::GetSystemWebProxy()
    $request.Timeout = $request.ReadWriteTimeout = 45000
    $response = $request.GetResponse()
    try {
        if ($response.ResponseUri.Scheme -ne 'https' -or [int]$response.StatusCode -ne 200) {
            throw '下载地址或响应异常。'
        }
        $source = $response.GetResponseStream()
        $dest = [IO.File]::Open($path, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
        try {
            $buffer = [byte[]]::new(131072)
            $next = 0
            while (($n = $source.Read($buffer, 0, $buffer.Length)) -gt 0) {
                if ($dest.Position + $n -gt $size) { throw '文件过大。' }
                $dest.Write($buffer, 0, $n)
                if ($dest.Position -ge $next) {
                    $percent = [Math]::Floor(100 * $dest.Position / $size)
                    Write-Output "正在下载声纹模型 · $percent%"
                    $next = $dest.Position + 1MB
                }
            }
        } finally { $dest.Dispose() }
    } finally { $response.Dispose() }
    if (-not (Test-SpeakerModel $path)) { throw '声纹模型校验失败。' }
}

try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    $dir = Join-Path $env:LOCALAPPDATA 'Xideng\speaker-v1'
    [void][IO.Directory]::CreateDirectory($dir)
    if ((Get-Item -LiteralPath $dir -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw '声纹模型目录为链接，已停止安装。'
    }
    $dest = Join-Path $dir 'campplus.onnx'
    if (-not (Test-SpeakerModel $dest)) {
        $stage = Join-Path $dir ('.campplus-' + [Guid]::NewGuid().ToString('N') + '.tmp')
        try {
            Save-SpeakerModel $stage
            if (-not [IO.File]::Exists($dest)) {
                [IO.File]::Move($stage, $dest)
            } elseif (-not (Test-SpeakerModel $dest)) {
                if ((Get-Item -LiteralPath $dest -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
                    throw '声纹模型为链接，已停止安装。'
                }
                [IO.File]::Replace($stage, $dest, "$stage.previous")
            }
        } finally {
            Remove-Item -LiteralPath $stage -Force -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath "$stage.previous" -Force -ErrorAction SilentlyContinue
        }
    }
    Write-Output '本地声纹模型已就绪。'
} catch {
    Write-Output ('安装失败。' + $_.Exception.Message)
    exit 1
}
