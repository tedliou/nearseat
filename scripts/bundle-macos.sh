#!/usr/bin/env bash
# 把編譯好的 nearseat-host 包裝成 Nearseat.app。
# 用法：bundle-macos.sh <執行檔> <輸出資料夾> [版本]
#
# macOS 依簽署身分記住權限。SIGN_IDENTITY 沒有設定時使用臨時簽署，每次更新都要重新允許權限。
set -euo pipefail

binary=$1
app=$2/Nearseat.app
version=${3:-0.0.0}

rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
cp "$binary" "$app/Contents/MacOS/nearseat-host"
sed "s/@VERSION@/${version#v}/" packaging/macos/Info.plist >"$app/Contents/Info.plist"
codesign --force --options runtime --sign "${SIGN_IDENTITY:--}" "$app"
echo "$app"
