# Howlite

Markdownをその場で整形しながら書けるノートアプリ。ノートは普通の`.md`ファイルとして保存し、GitHubのプライベートリポジトリと同期する。

対象: Linux / Windows / macOS / Android / iOS（Tauri 2）

## 予定

1. 最小版: フォルダを開く、その場で整形、自動保存（実装済み。日本語入力は実機で確認する）
2. GitHub同期: 実装済み
3. `[[リンク]]`、バックリンク、全文検索

## 開発

```sh
pnpm install
pnpm tauri dev      # 起動
pnpm test           # TypeScriptとRustのテスト
pnpm tauri build    # リリースビルド
```

Android:

```sh
export NDK_HOME="$ANDROID_HOME/ndk/<version>"
pnpm tauri android build --debug --apk --target aarch64
```

Windows、macOS、iOSは、GitHub Actionsの`build`を手動で実行して確認する。iPhoneへのインストールにはAppleの署名が必要。

## リリース

`package.json`、`src-tauri/tauri.conf.json`、`src-tauri/Cargo.toml`のバージョンを上げてmainに入れ、同じ番号のタグをpushする。

```sh
git tag v0.2.0 && git push origin v0.2.0
```

GitHub Actionsの`release`が、Linux（deb、rpm、AppImage。x86_64）、Windows（インストーラーのexe。x86_64）、Android（APK。arm64）をビルドしてリリースに添付する。手動で実行した場合はビルドだけ行い、公開しない。Windows版はコード署名をしていないため、初回の起動時に警告が出る。

Androidの署名鍵は最初に一度だけ作り、リポジトリのSecretsに登録する。鍵かパスワードをなくすと、インストール済みのアプリを更新できなくなるので、別の場所にも保管する。

```sh
keytool -genkeypair -storetype PKCS12 -keystore howlite.p12 -alias howlite \
  -keyalg RSA -keysize 4096 -validity 10000 -dname "CN=Howlite"
base64 -w0 howlite.p12   # ANDROID_KEYSTORE_BASE64 に登録する。パスワードは ANDROID_KEYSTORE_PASSWORD に
```

## 構成

| 場所 | 役割 |
|---|---|
| `src-tauri/src/vault.rs` | ファイルの読み書き。競合の検出、フォルダ外へのアクセス拒否 |
| `src-tauri/src/lib.rs` | Tauriコマンド、フォルダの選択と記憶 |
| `src-tauri/src/sync/engine.rs` | 同期の判断と競合処理。`simulation.rs`が複数端末、強制終了、同時pushを再現して検証する |
| `src-tauri/src/sync/github.rs`, `auth.rs` | GitHub APIとDevice Flowログイン |
| `src/sync.ts`, `src/syncDialog.ts` | 同期のタイミングと接続画面 |
| `src/session.ts` | 自動保存、ノートの切り替え、競合の解決 |
| `src/livePreview.ts` | その場での整形（Typora風の表示） |
| `src/editor.ts`, `src/main.ts` | エディタと画面 |

## 守ること

- 書いた内容を失わない。ディスク上のファイルが変わっていたら上書きせず、競合として扱う。
- 読めない、応答が欠けている、といった時に「削除された」と判断しない。force pushもしない。
- ノートのバイト列を勝手に変えない（改行コード、BOM、末尾の改行）。
- 日本語の変換中は、本文や装飾を作り直さない。
- 端末に`git`コマンドがある前提にしない（Android / iOSにはない）。
