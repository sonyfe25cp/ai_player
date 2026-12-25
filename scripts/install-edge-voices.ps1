# Self-contained Windows x64 environment. The app embeds this script with include_str!.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$stage = $null

# SHA-256 from python.org's signed release metadata and the exact PyPI wheels.
$archives = @(
    '4acbed6dd1c744b0376e3b1cf57ce906f9dc9e95e68824584c8099a63025a3c3 https://www.python.org/ftp/python/3.12.10/python-3.12.10-embed-amd64.zip'
    '9243213661e29250eb41368e5daa826fc017156c3b8a11440826b2e3ed376472 https://files.pythonhosted.org/packages/71/43/1947f06babed6b3f1d7f38b0c767f52df66bfb2bc10b468c4a7de9eceff2/aiohappyeyeballs-2.7.1-py3-none-any.whl'
    '2cc38a4f2b516bef1714e690df87a0e043faf1a7693c82d860091684453d5111 https://files.pythonhosted.org/packages/ae/ce/1f08114679d49655b30a6e0a29858375c94b82c1de1a0bd0a20c2fee8b02/aiohttp-3.14.5-cp312-cp312-win_amd64.whl'
    '053243f8b92b990551949e63930a839ff0cf0b0ebbe0597b0f3fb19e1a0fe82e https://files.pythonhosted.org/packages/fb/76/641ae371508676492379f16e2fa48f4e2c11741bd63c48be4b12a6b09cba/aiosignal-1.4.0-py3-none-any.whl'
    'c647aa4a12dfbad9333ca4e71fe62ddc36f4e63b2d260a37a8b83d2f043ac309 https://files.pythonhosted.org/packages/64/b4/17d4b0b2a2dc85a6df63d1157e028ed19f90d4cd97c36717afef2bc2f395/attrs-26.1.0-py3-none-any.whl'
    '7422df25243767b9877031a2248cb14d09ddac9beee846f4cef3d5c9191d488f https://files.pythonhosted.org/packages/6d/39/5eec3296860b94ac20bb8ed807725b88f6adfab3f343df592afd975f5f86/certifi-2026.11.20-py3-none-any.whl'
    'af0a696013273e8637d44fa3fc7b261d6a3f00f1a28de6994e053a34037b2953 https://files.pythonhosted.org/packages/99/9c/bb606289e957c132413eaa14e4b35f8a1525c57b9a690abe6c4d871c09c7/edge_tts-7.4.2-py3-none-any.whl'
    '34187385b08f866104f0c0617404c8eb08165ab1272e884abc89c112e9c00746 https://files.pythonhosted.org/packages/b8/af/38e51a553dd66eb064cdf193841f16f077585d4d28394c2fa6235cb41765/frozenlist-1.8.0-cp312-cp312-win_amd64.whl'
    '31a31af1332d71003834bba75d6ace36b5c68932a27e803d745d3fb0e78988e4 https://files.pythonhosted.org/packages/30/a7/caf58945e4b58d65a2e1600a58874c054186ed409c4ea39de423a0862dcb/idna-3.22-py3-none-any.whl'
    'cd2d5b45b50c198508925e8cde52a3ad8d88a236e868f36bb01774edebecd5b2 https://files.pythonhosted.org/packages/7a/9f/4df73f92cde041027e20c2639c89e4b49d83282ee11cc39b9c56362d2eb6/multidict-7.3.0-cp312-cp312-win_amd64.whl'
    '98914de2c4d7f0f9f4a8c6ea4bf05841f4175796941e3ef7d47eb718f22311fb https://files.pythonhosted.org/packages/58/7b/6e8ef26f6d510a7916064fec68d55fcbfbdf7eb01e377480d66a122152d8/propcache-0.5.4-cp312-cp312-win_amd64.whl'
    'f0b0622e567335c8fabaaa659f1b33bcb6ddfe2e496071b743aa113f8774f2d3 https://files.pythonhosted.org/packages/99/55/db07de81b5c630da5cbf5c7df646580ca26dfaefa593667fc6f2fe016d2e/tabulate-0.10.0-py3-none-any.whl'
    '481caa481374e813c1b176ada14e97f1f67a4539ce9cfeb3f350d78d6370c2e8 https://files.pythonhosted.org/packages/49/d3/b8441a820a491ddfc024b0b0cf0393375b75ea13866d9c66727e54c2fc80/typing_extensions-4.16.0-py3-none-any.whl'
    '7d575b54cb3863ef9bc290ea4b009999d55dc237326131e4853cf33e888fee03 https://files.pythonhosted.org/packages/bb/cc/51a7b4abf4ac593b8e7eb3794b28e5a35ae26eed8bc04787628d215af82f/yarl-1.25.1-cp312-cp312-win_amd64.whl'
)

function Save-VoiceArchive([Uri]$url, [string]$path, [string]$sha) {
    for ($attempt = 1; $attempt -le 3; $attempt++) {
        try {
            $request = [Net.HttpWebRequest]::CreateHttp($url)
            $request.Proxy = $proxy
            $request.AllowAutoRedirect = $false
            $request.Timeout = $request.ReadWriteTimeout = 30000
            $response = $request.GetResponse()
            try {
                if ([int]$response.StatusCode -ne 200) { throw '下载响应异常' }
                $file = [IO.File]::Create($path)
                try { $response.GetResponseStream().CopyTo($file) }
                finally { $file.Dispose() }
            } finally { $response.Dispose() }
            break
        } catch {
            if ($attempt -eq 3) { throw "下载 $($url.Segments[-1]) 失败，请检查网络或系统代理。" }
            Write-Output '下载中断，正在重试…'
            Start-Sleep -Seconds $attempt
        }
    }
    if ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $sha) {
        throw "$($url.Segments[-1]) 校验失败，请重新安装。"
    }
}

try {
    if (-not [Environment]::Is64BitOperatingSystem) { throw '需要 64 位 Windows。' }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    $proxy = [Net.WebRequest]::GetSystemWebProxy()
    $root = [IO.Path]::GetFullPath((Join-Path $env:LOCALAPPDATA 'Xideng'))
    $target = Join-Path $root 'edge-tts-7.4.2'
    if ((Test-Path -LiteralPath $target) -and
        (-not [IO.File]::Exists((Join-Path $target '.xideng-runtime')) -or
         ((Get-Item -LiteralPath $target -Force).Attributes -band [IO.FileAttributes]::ReparsePoint))) {
        throw '安装目录已被占用，未覆盖原有文件。'
    }
    $stage = Join-Path $root ('.edge-install-' + [Guid]::NewGuid().ToString('N'))
    $published = $false
    $runtime = Join-Path $stage 'runtime'
    $packages = Join-Path $runtime 'packages'
    $archive = Join-Path $stage 'package.zip'
    [void][IO.Directory]::CreateDirectory($runtime)
    $i = 0
    foreach ($entry in $archives) {
        $sha, $url = $entry.Split(' ')
        $i++
        Write-Output "下载并校验 $i/$($archives.Count) · $([IO.Path]::GetFileName($url))"
        Save-VoiceArchive $url $archive $sha
        $dest = if ($i -eq 1) { $runtime } else { $packages }
        [IO.Compression.ZipFile]::ExtractToDirectory($archive, $dest)
    }

    Write-Output '正在检查微软在线语音组件…'
    $paths = @('python312.zip', '.', 'packages')
    [IO.File]::WriteAllLines((Join-Path $runtime 'python312._pth'), $paths, [Text.Encoding]::ASCII)
    $check = "import edge_tts, importlib.metadata as m; assert m.version('edge-tts') == '7.4.2'"
    & (Join-Path $runtime 'python.exe') -B -X utf8 -c $check
    if ($LASTEXITCODE -ne 0) { throw '语音组件未通过自检，请重试。' }
    [IO.File]::WriteAllText((Join-Path $runtime '.xideng-runtime'), '7.4.2')

    # Only publish a complete, tested runtime. Keep the current copy on failure.
    $backup = Join-Path $stage 'previous'
    if ([IO.Directory]::Exists($target)) { [IO.Directory]::Move($target, $backup) }
    try {
        [IO.Directory]::Move($runtime, $target)
        $published = $true
    } catch {
        if ([IO.Directory]::Exists($backup)) { [IO.Directory]::Move($backup, $target) }
        throw
    }
    Write-Output '微软在线语音运行组件已安装；音色由服务在线提供。'
} catch {
    Write-Output ('安装失败。' + $_.Exception.Message)
    exit 1
} finally {
    if ($stage -and ([IO.Path]::GetDirectoryName($stage) -eq $root) -and
        ([IO.Path]::GetFileName($stage) -match '^\.edge-install-[a-f0-9]{32}$') -and
        ($published -or -not [IO.Directory]::Exists((Join-Path $stage 'previous')))) {
        Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
    }
}
