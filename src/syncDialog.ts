import { invoke } from "@tauri-apps/api/core";
import { describe } from "./errors.ts";

/** The dialog for logging in, choosing a repository and disconnecting. */

interface Info {
  available: boolean;
  login: string | null;
  repo: string | null;
}

type Action = [label: string, run: () => unknown, kind?: "main" | "quiet"];

export class SyncDialog {
  private dialog = document.getElementById("sync-dialog") as HTMLDialogElement;
  private body = document.getElementById("sync-body") as HTMLElement;
  private onChange: () => void;
  /** Bumped whenever the view changes, so late answers cannot replace a newer one. */
  private view = 0;

  constructor(onChange: () => void) {
    this.onChange = onChange;
    this.dialog.addEventListener("close", () => this.view++);
    document.getElementById("sync-close")!.onclick = () => this.dialog.close();
  }

  async open(needsLogin = false): Promise<void> {
    this.show("GitHubと同期", ["確認しています…"]);
    this.dialog.showModal();
    await this.step(async () => {
      const info = await invoke<Info>("sync_info");
      if (!info.available) {
        this.show("GitHubと同期", ["アプリがまだGitHubに登録されていないため、使えません。"]);
      } else if (!info.login || needsLogin) this.welcome();
      else if (!info.repo) await this.repos();
      else this.connected(info.login, info.repo);
    });
  }

  private welcome(): void {
    this.show(
      "GitHubと同期",
      ["ノートを自分のプライベートリポジトリに保存し、他の端末と同期します。"],
      [["GitHubにログイン", () => this.login(), "main"]],
    );
  }

  private async login(): Promise<void> {
    const code = await invoke<string>("start_login");
    const shown = document.createElement("output");
    shown.className = "code";
    shown.textContent = code;
    const view = this.show(
      "GitHubにログイン",
      ["GitHubの画面で、このコードを入力してください。", shown],
      [["コードをコピーしてGitHubを開く", async () => {
        await navigator.clipboard?.writeText(code).catch(() => {});
        await invoke("open_login_page");
      }, "main"]],
    );
    try {
      await invoke("finish_login");
    } catch (e) {
      if (view === this.view) throw e;
      return;
    }
    this.onChange();
    if (view === this.view) await this.next();
  }

  private async next(): Promise<void> {
    const info = await invoke<Info>("sync_info");
    if (info.repo && info.login) this.connected(info.login, info.repo);
    else await this.repos();
  }

  private async repos(): Promise<void> {
    const view = this.show("リポジトリを選ぶ", ["読み込んでいます…"]);
    const names = await invoke<string[]>("list_repos");
    if (view !== this.view) return;
    if (!names.length) {
      this.show(
        "リポジトリを選ぶ",
        ["使えるプライベートリポジトリがありません。GitHub Appをノート用のリポジトリにインストールしてください。"],
        [["もう一度読み込む", () => this.repos()]],
      );
      return;
    }
    this.show(
      "リポジトリを選ぶ",
      ["このフォルダとリポジトリのノートを合わせます。どちらのノートも削除されません。"],
      names.map((name) => [name, async () => {
        await invoke("connect_repo", { name });
        this.dialog.close();
        this.onChange();
      }]),
    );
  }

  private connected(login: string, repo: string): void {
    this.show("GitHubと同期", [`${repo} と同期しています（${login}）。`], [
      ["今すぐ同期", () => {
        this.dialog.close();
        this.onChange();
      }, "main"],
      ["同期をやめる", async () => {
        await invoke("disconnect_repo");
        this.dialog.close();
        this.onChange();
      }, "quiet"],
      ["ログアウト", async () => {
        await invoke("logout");
        this.dialog.close();
        this.onChange();
      }, "quiet"],
    ]);
  }

  private show(title: string, content: (string | Node)[], actions: Action[] = []): number {
    const heading = document.createElement("h2");
    heading.textContent = title;
    const parts = content.map((part) => {
      if (part instanceof Node) return part;
      const p = document.createElement("p");
      p.textContent = part;
      return p;
    });
    const buttons = document.createElement("div");
    buttons.className = "actions";
    for (const [label, run, kind] of actions) {
      const button = document.createElement("button");
      button.textContent = label;
      if (kind) button.dataset.kind = kind;
      button.onclick = () => void this.step(run);
      buttons.append(button);
    }
    this.body.replaceChildren(heading, ...parts, buttons);
    return ++this.view;
  }

  private async step(run: () => unknown): Promise<void> {
    try {
      await run();
    } catch (e) {
      this.show("GitHubと同期", [describe(e)], [["やり直す", () => this.reopen()]]);
    }
  }

  private async reopen(): Promise<void> {
    this.dialog.close();
    await this.open();
  }
}
