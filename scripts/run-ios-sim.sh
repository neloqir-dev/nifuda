#!/bin/bash
# iOS シミュレータ用のアプリを作る（Tauri の CLI を通さない手順）。
#
# `tauri ios dev` は、入っているシミュレータの版と Xcode の SDK の版が違うと
# 止まってしまう。ここでは Rust の部分を自分でビルドして Xcode に渡す。
#
#   scripts/run-ios-sim.sh [シミュレータの名前か ID]
#
# 出来上がった .app の場所を最後に表示する。
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

DEVICE="${1:-iPhone 17}"
OUT="${NIFUDA_IOS_OUT:-$PWD/target/ios-sim}"
APPLE=src-tauri/gen/apple

# 画面のファイルをアプリの中に入れる（入れないと開発用サーバーを探しに行く）
cargo build --target aarch64-apple-ios-sim -p nifuda --lib --features tauri/custom-protocol
mkdir -p "$APPLE/Externals/arm64/debug"
cp target/aarch64-apple-ios-sim/debug/libnifuda_lib.a "$APPLE/Externals/arm64/debug/libapp.a"

cd "$APPLE"
# Xcode 側から Rust をビルドし直す手順は、上で済ませたので外す
cp project.yml project.yml.keep
trap 'mv -f project.yml.keep project.yml' EXIT
python3 - <<'EOF'
s = open('project.yml').read()
i = s.find('    preBuildScripts:')
if i >= 0:
    s = s[:i]
open('project.yml', 'w').write(s)
EOF
xcodegen generate --quiet
# xcodegen は Info.plist を作り直すので、近くの端末を探す許可などをここで足す
/usr/libexec/PlistBuddy -c "Merge ../../Info.ios.plist" nifuda_iOS/Info.plist

case "$DEVICE" in
  *-*-*-*-*) DEST="id=$DEVICE" ;;
  *) DEST="platform=iOS Simulator,name=$DEVICE" ;;
esac
xcodebuild -project nifuda.xcodeproj -scheme nifuda_iOS -configuration debug \
  -sdk iphonesimulator -destination "$DEST" -derivedDataPath "$OUT" \
  ARCHS=arm64 ONLY_ACTIVE_ARCH=YES CODE_SIGNING_ALLOWED=NO build \
  | grep -E "error:|\*\* BUILD" || true

echo "$OUT/Build/Products/debug-iphonesimulator/Nifuda.app"
