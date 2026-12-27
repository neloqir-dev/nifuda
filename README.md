# Nifuda

端末どうしで直接ファイルを送るアプリ。Rust 製。

- **近くの端末へ**: 同じ Wi‑Fi・LAN にいる端末が自動で一覧に出る。押すと送れる。
- **離れた相手へ**: 相手の「共有コード」を貼り付けて送る。インターネット越しでも端末どうしを直接つなぎ、直接つなげないときだけ中継サーバーを経由する。
- **閉じたら終わる**: 窓を閉じるとアプリは終了し、通信も待ち受けも止まる。トレイ常駐・自動起動・裏で動くサービスは持たない。スマートフォンでも常駐の仕組みは入れていない（アプリを終了すれば止まる）。
- **勝手に保存しない**: 届いたら毎回、受け取るかどうかを尋ねる。
- アカウント不要。通信は端末間で暗号化される（中継サーバーは中身を読めない）。

## 構成

| 場所 | 中身 |
|---|---|
| `crates/core` | 転送エンジン。画面を持たない。通信は [iroh](https://iroh.computer)（QUIC）、近くの端末探しは mDNS |
| `src-tauri` | アプリ本体（[Tauri 2](https://tauri.app)）。窓・ファイル選択・設定の保存 |
| `ui` | 画面。素の HTML / CSS / JS（ビルド不要） |

## 対応と確認の状況

| OS | 状況 |
|---|---|
| macOS | アプリを起動して送受信・終了時の動きまで確認済み |
| Ubuntu | Docker の Ubuntu 24.04 でテスト通過、`.deb` 作成まで確認済み（画面は未確認） |
| iOS | シミュレータで起動し、Mac から受け取って「ファイル」に保存されるところまで確認済み |
| Android | エミュレータで起動し、共有コードで Mac と送受信、「ダウンロード › Nifuda」への保存まで確認済み |
| Windows | 手元では未確認。GitHub Actions（`.github/workflows/build.yml`）の Windows でテストとインストーラー作成をする |

## 動かす（パソコン）

```bash
npm install
cargo run -p nifuda
```

配布用にまとめるときは、その OS の上で:

```bash
npx tauri build
```

- macOS: `.app` と `.dmg`
- Windows: `.exe` インストーラー（WebView2 が要る。Windows 10/11 には通常入っている）
- Ubuntu: `.deb`。事前に `sudo apt install libwebkit2gtk-4.1-dev build-essential libssl-dev libayatana-appindicator3-dev librsvg2-dev`

Mac から Ubuntu 用を作るには Docker を使う（テストも中で走る）。出来たものは `dist/ubuntu/` に出る。

```bash
scripts/build-ubuntu.sh
```

GitHub に push すると、Windows・Ubuntu・macOS それぞれでテストとビルドが走り、成果物が Actions の画面から落とせる。

## Android

Android Studio（JDK と SDK・NDK）と、Rust の Android 向けターゲットが要る。

```bash
export JAVA_HOME="/Applications/Android Studio.app/Contents/jbr/Contents/Home"
export ANDROID_HOME="$HOME/Library/Android/sdk"
export NDK_HOME="$ANDROID_HOME/ndk/<入っている版>"
npx tauri android dev            # エミュレータや実機で動かす
npx tauri android build --apk    # APK を作る
```

- 配る APK には署名が要る。`src-tauri/gen/android/keystore.properties`（公開しない）に `storeFile` `password` `keyAlias` を書くと、リリース版に署名が付く。GitHub Actions では Secrets の `ANDROID_KEY_BASE64` `ANDROID_KEY_PASSWORD` `ANDROID_KEY_ALIAS` を使う。
- 送るファイルは Android の選択画面から選ぶ。受け取ったものは「ダウンロード › Nifuda」に入る。
- エミュレータは仮想のネットワークの中にいるので「近くの端末」には出ない。共有コードでは送受信できる。実機どうしなら同じ Wi‑Fi で見つかる。

## iOS

Xcode と、Rust の iOS 向けターゲット、`xcodegen` が要る。

```bash
npx tauri ios dev
```

入っているシミュレータの版と Xcode の SDK の版が違うと、上のコマンドは「SDK が無い」と言って止まる。そのときは次で作れる（最後に `.app` の場所が出るので、`xcrun simctl install booted <場所>` で入れる）。

```bash
scripts/run-ios-sim.sh "iPhone 17"
```

- 受け取ったものは「ファイル」アプリ › この iPhone 内 › Nifuda に入る。
- 実機に入れるには Apple Developer の署名が要る。また実機で「近くの端末」を探すには、Apple に申請して得るマルチキャストの許可（entitlement）が要る見込みで、ここは未確認。共有コードでの送受信には要らない。
- `src-tauri/gen/apple` を作り直したときは、`project.yml` の `dependencies` に `- sdk: libresolv.tbd` を足す（無いとリンクで失敗する）。

## テスト

2台分のエンジンを同じマシンで動かし、実際に送って受け取る。ネットワークが要る。

```bash
cargo test -p nifuda-core
```

## 知っておくこと

- 共有コードは約120文字ある。短い数字コードにするには、コードと端末を引き合わせる自前のサーバーが要るため、今は入れていない。
- 中継サーバーは iroh の開発元（number 0）が公開しているものを使っている。自前のものに替えられる。
- 中断した転送の途中からの再開は未対応（最初から送り直しになる）。途中で止めた時、先に届いたファイルは保存先に残り、その数を画面に出す（Android では知らせず、アプリの中に残る）。
- まだ答えていない申し込みは、1台から5件、全部で20件まで。超えた分は、送る側に「少し待って」と出る。特定の相手を止める機能と、共有コードを作り直す機能は無い。
- 空のフォルダも送る（両方が、この仕組みの入った版の時）。空のフォルダだけを送る事はできない。
- macOS では、受け取ったものに「外から来た」印を付ける。Windows ではまだ付けていない。
