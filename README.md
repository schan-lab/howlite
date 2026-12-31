# Howlite

Markdownをその場で整形しながら書けるノートアプリ。ノートは普通の`.md`ファイルとして保存し、GitHubのプライベートリポジトリと同期する（同期は未実装）。

対象: Linux / Windows / macOS / Android / iOS（Tauri 2）

## 予定

1. 最小版: フォルダを開く、その場で整形、自動保存（実装済み。日本語入力は実機で確認する）
2. GitHub同期: GitHub APIを使い、Rustで1つだけ実装して全プラットフォームで共用する。force pushはしない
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

## 構成

| 場所 | 役割 |
|---|---|
| `src-tauri/src/vault.rs` | ファイルの読み書き。競合の検出、フォルダ外へのアクセス拒否 |
| `src-tauri/src/lib.rs` | Tauriコマンド、フォルダの選択と記憶 |
| `src/session.ts` | 自動保存、ノートの切り替え、競合の解決 |
| `src/livePreview.ts` | その場での整形（Typora風の表示） |
| `src/editor.ts`, `src/main.ts` | エディタと画面 |

## 守ること

- 書いた内容を失わない。ディスク上のファイルが変わっていたら上書きせず、競合として扱う。
- ノートのバイト列を勝手に変えない（改行コード、BOM、末尾の改行）。
- 日本語の変換中は、本文や装飾を作り直さない。
- 端末に`git`コマンドがある前提にしない（Android / iOSにはない）。
