#!/usr/bin/env bash
# Ubuntu 24.04 のコンテナの中でテストとビルドを行い、.deb を dist/ubuntu に出す。
#   使い方: scripts/build-ubuntu.sh
# Docker が動いている必要がある。出来上がるのは、動かしているマシンと同じ CPU 向け
# （Apple シリコンの Mac なら arm64、Intel/AMD なら amd64）。
set -euo pipefail
cd "$(dirname "$0")/.."

docker run --rm \
  -v "$PWD":/src:ro \
  -v nifuda-ubuntu-target:/target \
  -v nifuda-ubuntu-cargo:/root/.cargo/registry \
  -v nifuda-ubuntu-tools:/tools \
  -v "$PWD/dist/ubuntu":/out \
  -e CARGO_TARGET_DIR=/target \
  -e DEBIAN_FRONTEND=noninteractive \
  ubuntu:24.04 bash -euo pipefail -c '
    apt-get update -qq
    apt-get install -y -qq --no-install-recommends \
      build-essential curl ca-certificates pkg-config file xdg-utils \
      libwebkit2gtk-4.1-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev \
      >/dev/null
    curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal >/dev/null
    . /root/.cargo/env
    # 読み取り専用の元ファイルを汚さないよう、作業用に写してから作る
    mkdir /work && cd /src && tar --exclude=./target --exclude=./dist --exclude=./node_modules -cf - . | tar -xf - -C /work && cd /work
    # Tauri のビルド道具。初回だけ数分かかり、2回目以降は使い回す
    [ -x /tools/bin/cargo-tauri ] || cargo install --quiet --root /tools tauri-cli --version "^2" --locked
    export PATH="/tools/bin:$PATH"
    cargo test -p nifuda-core -- --test-threads=1
    cd src-tauri && cargo tauri build --bundles deb
    cp /target/release/bundle/deb/*.deb /out/
    ls -la /out
  '
