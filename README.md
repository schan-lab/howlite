# Howlite

A note-taking app that formats Markdown in place as you write. Notes are plain `.md` files, synced with a private GitHub repository.

Platforms: Linux / Windows / macOS / Android / iOS (Tauri 2)

## Syncing with GitHub

Sync is optional; without it, notes stay on the device. It keeps your own notes the same across your devices, and is not meant for editing together.

1. Create a private repository for your notes. Public repositories are not offered.
2. Install the [GitHub App](https://github.com/apps/howlite-schan-lab) and choose "Only select repositories" with that one repository.
3. In Howlite, select 「GitHubと同期する…」 at the bottom of the note list, log in with the code it shows, and pick the repository.

While connected, Howlite syncs every minute and shortly after you stop typing. If the same passage was edited on two devices, both versions are kept. The app talks to GitHub directly, with no server in between.

## Command line and AI agents

`howlite-cli` comes with the desktop app and reads and writes the same notes. Run `howlite-cli --help` for all commands.

```sh
howlite-cli search meeting
echo "- buy milk" | howlite-cli append shopping
```

It is also an MCP server. In Claude Code, for example:

```sh
claude mcp add --scope user howlite -- howlite-cli mcp
```

It uses the folder open in the app; `--vault DIR` or `$HOWLITE_VAULT` picks another. Like the app, it does not overwrite a note that has changed since it was read, and it refuses paths outside the folder. It cannot delete notes, and it does not sync by itself: the app does that while it is running.

The deb and rpm packages put `howlite-cli` on the `PATH`. On Windows it is in the folder where Howlite is installed. The AppImage does not expose it.

## Roadmap

1. Minimal version: open a folder, format in place, save automatically (done; Japanese input still needs checking on real devices)
2. GitHub sync (done)
3. `[[links]]`, backlinks and full-text search

## Development

```sh
pnpm install
pnpm tauri dev      # run the app
pnpm test           # TypeScript and Rust tests
pnpm tauri build    # release build
```

Android:

```sh
export NDK_HOME="$ANDROID_HOME/ndk/<version>"
pnpm tauri android build --debug --apk --target aarch64
```

To check Windows, macOS and iOS, run the `build` workflow on GitHub Actions by hand. Installing on an iPhone requires Apple code signing.

## Releasing

Raise the version in `package.json`, `src-tauri/tauri.conf.json` and `src-tauri/Cargo.toml`, merge that into main, then push a tag with the same number.

```sh
git tag v0.2.0 && git push origin v0.2.0
```

The `release` workflow builds for Linux (deb, rpm and AppImage; x86_64), Windows (exe installer; x86_64) and Android (APK; arm64), and attaches the files to the release. Started by hand, it only builds and publishes nothing. The Windows build is not code-signed, so Windows shows a warning the first time it runs.

Create the Android signing key once and store it in the repository secrets. Keep a copy somewhere else too: without the key and its password, installed apps can no longer be updated.

```sh
keytool -genkeypair -storetype PKCS12 -keystore howlite.p12 -alias howlite \
  -keyalg RSA -keysize 4096 -validity 10000 -dname "CN=Howlite"
base64 -w0 howlite.p12   # goes into ANDROID_KEYSTORE_BASE64, the password into ANDROID_KEYSTORE_PASSWORD
```

## Structure

| Location | Role |
|---|---|
| `src-tauri/src/vault.rs` | Reads and writes files, detects conflicts, refuses access outside the folder |
| `src-tauri/src/lib.rs` | Tauri commands; choosing and remembering the folder |
| `src-tauri/src/sync/engine.rs` | Sync decisions and conflict handling. `simulation.rs` tests them with several devices, crashes and concurrent pushes |
| `src-tauri/src/sync/github.rs`, `auth.rs` | GitHub API and device flow login |
| `src-tauri/src/bin/howlite-cli/` | Command line and MCP server, built on `vault.rs` |
| `src/sync.ts`, `src/syncDialog.ts` | When to sync, and the connection dialog |
| `src/session.ts` | Autosave, switching notes, resolving conflicts |
| `src/livePreview.ts` | In-place formatting, similar to Typora |
| `src/editor.ts`, `src/main.ts` | Editor and user interface |

## Principles

- Never lose what was written. If a file has changed on disk, treat it as a conflict instead of overwriting it.
- Never take an unreadable file or an incomplete response to mean "deleted". Never force push.
- Never change the bytes of a note on our own (line endings, BOM, trailing newline).
- Never rebuild the text or its decorations during Japanese input conversion.
- Never assume the device has a `git` command (Android and iOS do not).

## License

[MIT-0](LICENSE): do anything you like with it, no credit needed. It comes with no warranty, and the author accepts no liability.

Some files in this repository belong to others and keep their own terms:

- The app icons (`src-tauri/icons/` and the Android launcher icons) are still the default [Tauri](https://github.com/tauri-apps/tauri) logo, licensed CC BY-NC-ND.
- The Gradle wrapper in `src-tauri/gen/android/` is licensed Apache-2.0.
