#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
out="$(mktemp -d "${TMPDIR:-/tmp}/xideng-smoke.XXXXXXXX")"
echo "$out"
app="$out/Smoke.app"
cp -R "$1" "$app"
plutil -replace CFBundleIdentifier -string "top.bogua.xideng.smoke" "$app/Contents/Info.plist"
swiftc -parse-as-library -target "$(uname -m)-apple-macosx14.0" ASR.swift RoleStream.swift Capture.swift LiveConversation.swift LiveInput.swift VoiceSegmenter.swift Conversation.swift MainView.swift Preferences.swift Settings.swift State.swift Study.swift Style.swift tools/Smoke.swift -o "$app/Contents/MacOS/Xideng"
codesign -fs - "$app"
"$app/Contents/MacOS/Xideng" "$out"
