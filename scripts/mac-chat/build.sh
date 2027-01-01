#!/bin/bash
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd -P)"
if [[ $# -lt 1 || $# -gt 2 || "$1" != /* || ! -f "$1" || ! -x "$1" ]]; then
  echo "用法：$0 /绝对路径/xideng [输出目录]" >&2
  exit 2
fi
output="${2:-$(cd "$here/../../.." && pwd -P)/溪灯语音包}"
app="$output/溪灯问答.app"
contents="$app/Contents"
mkdir -p "$contents"/{MacOS,Resources}
swiftc -parse-as-library -target "$(uname -m)-apple-macosx14.0" -O "$here/Chat.swift" -o "$contents/MacOS/XidengChat"
install -m 755 "$1" "$contents/Resources/xideng"
cat > "$contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>top.bogua.xideng.chat</string>
<key>CFBundleName</key><string>溪灯问答</string>
<key>CFBundleDisplayName</key><string>溪灯问答</string>
<key>CFBundleExecutable</key><string>XidengChat</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
<key>CFBundleShortVersionString</key><string>1.0</string>
<key>CFBundleVersion</key><string>1</string>
<key>CFBundleDevelopmentRegion</key><string>zh_CN</string>
<key>LSMinimumSystemVersion</key><string>14.0</string>
<key>NSMicrophoneUsageDescription</key><string>仅在你点击麦克风或按下 ⌃⌥K 后录制本次问题，最多 20 秒。录音在本机转写后删除。</string>
</dict></plist>
PLIST
plutil -lint "$contents/Info.plist"
codesign --force --sign - "$contents/Resources/xideng"
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"
printf '%s\n' "$app"
