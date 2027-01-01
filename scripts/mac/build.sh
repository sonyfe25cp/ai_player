#!/bin/bash
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd -P)"
if [[ $# -lt 1 || $# -gt 2 || "$1" != /* || ! -f "$1" || ! -x "$1" ]]; then
    echo "用法：$0 /绝对路径/xideng [输出目录]" >&2
    exit 2
fi
root="$(cd "$here/../.." && pwd -P)"
profile="$(cd "$(dirname "$1")/.." && pwd -P)"
if [[ ! -x "$profile/wow" ]]; then
    echo "请在同一构建目录编译 --example xideng --bin wow" >&2
    exit 2
fi
revision="$(git -C "$root" rev-parse --verify HEAD)"
branch="$(git -C "$root" branch --show-current)"
pack="$(cd "$here/../../.." && pwd -P)/溪灯语音包"
output="${2:-$pack}"
mkdir -p "$output"
output="$(cd "$output" && pwd -P)"
destination="$output/溪灯.app"
stage="$(mktemp -d "$output/.xideng-build.XXXXXXXX")"
cleanup_build() {
    if [[ -e "$stage/previous.app" && ! -e "$destination" ]]; then
        mv "$stage/previous.app" "$destination" || return
    fi
    rm -r "$stage"
}
trap cleanup_build EXIT
app="$stage/溪灯.app"
contents="$app/Contents"
resources="$contents/Resources"
mkdir -p "$contents/MacOS" "$resources"/{roles,鲸鱼娘,甘雨,study}
swiftc -parse-as-library -target "$(uname -m)-apple-macosx14.0" -O "$here"/*.swift -o "$contents/MacOS/Xideng"
install -m 755 "$1" "$resources/xideng"
install -m 755 "$profile/wow" "$resources/wow"
install -m 644 "$root/docs/video-study.md" "$root/games/wow-forever/CLI.md" "$resources/"
install -m 644 "$root"/games/wow-forever/study/{quest,farming,battleground}.json "$resources/study/"
# Validate the actual bundled binary and traces. No input or game access.
"$resources/wow" study-profiles | python3 -c '
import json, sys
data = json.load(sys.stdin)
if data["mode"] != "read_only" or len(data["profiles"]) != 9 or len(data["scenarios"]) != 3:
    sys.exit("复盘主题校验未通过")'
for scenario in quest farming battleground; do
    "$resources/wow" study-replay "$resources/study/$scenario.json" | python3 -c '
import json, sys
r = json.load(sys.stdin)
if r["scenario"] != sys.argv[1] or r["observed_outcomes"] != 1 or r["rejected_samples"] != 0 or r["input_dispatch"] is not False:
    sys.exit("复盘样例校验未通过")' "$scenario"
done
install -m 644 "$here/Xideng.icns" "$pack/local-voices.json" "$resources/"
for role in 鲸鱼娘 甘雨; do
    install -m 644 "$pack/$role/${role}试听.html" "$resources/$role/"
done
install -m 644 "$here"/../jingjing/{server,manage,ganyu}.py "$resources/roles/"
install -m 644 "$here"/{asr,ganyu_stream}.py "$resources/"
if [[ -f "$HOME/Models/Xideng-Jingjing/cpp/build/libbreeze_core.a" ]]; then
    "$here/breeze/build.sh" "$resources/breeze-stream"
    codesign --force --sign - "$resources/breeze-stream"
fi
cat > "$contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>top.bogua.xideng.mac</string>
<key>CFBundleName</key><string>溪灯</string>
<key>CFBundleDisplayName</key><string>溪灯</string>
<key>CFBundleExecutable</key><string>Xideng</string>
<key>CFBundleIconFile</key><string>Xideng.icns</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
<key>CFBundleShortVersionString</key><string>1.4</string>
<key>CFBundleVersion</key><string>5</string>
<key>CFBundleDevelopmentRegion</key><string>zh_CN</string>
<key>LSMinimumSystemVersion</key><string>14.0</string>
<key>NSMicrophoneUsageDescription</key><string>用于麦克风测试、语音提问和你主动开启的连续聆听。录音在本机转写后删除。</string>
</dict></plist>
PLIST
plutil -insert XidengRevision -string "$revision" "$contents/Info.plist"
plutil -insert XidengSourceBranch -string "$branch" "$contents/Info.plist"
plutil -lint "$contents/Info.plist"
codesign --force --sign - "$resources/wow"
codesign --force --sign - "$resources/xideng"
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"
codesign --verify --strict "$resources/wow"
codesign --verify --strict "$resources/xideng"
if [[ -e "$destination" ]]; then
    mv "$destination" "$stage/previous.app"
fi
mv "$app" "$destination"
printf '%s\n' "$destination"
