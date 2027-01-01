#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
out="$(mktemp -d "${TMPDIR:-/tmp}/xideng-live.XXXXXXXX")"
echo "$out"
app="$out/LiveTests.app"
cp -R "$1" "$app"
plutil -replace CFBundleIdentifier -string "top.bogua.xideng.livetests" "$app/Contents/Info.plist"
swiftc -parse-as-library -target "$(uname -m)-apple-macosx14.0" VoiceSegmenter.swift tools/SegmenterTests.swift -o "$out/segment-test"
"$out/segment-test"
swiftc -parse-as-library -target "$(uname -m)-apple-macosx14.0" ASR.swift RoleStream.swift Capture.swift Conversation.swift LiveConversation.swift LiveInput.swift VoiceSegmenter.swift MainView.swift Preferences.swift Settings.swift State.swift Study.swift Style.swift tools/LiveTests.swift -o "$app/Contents/MacOS/Xideng"
cat > "$app/Contents/Resources/xideng" <<'MOCK'
#!/bin/sh
if [ "$1" = speak ]; then
    cat >/dev/null
    sleep .3
    echo "test voice unavailable" >&2
    exit 1
fi
[ "$1" = ask ] || exit 2
cat >/dev/null
sleep .25
echo '{"answer":"测试回复","topic":"quest:7","source":"本地夹具"}'
MOCK
codesign -fs - "$app"
shift
"$app/Contents/MacOS/Xideng" "$out" "$@"
