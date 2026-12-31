import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Editor } from "./editor.ts";
import { NoteSession, type SaveState, type WriteOutcome } from "./session.ts";
import "./styles.css";

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const isMobile = /Android|iPhone|iPad/.test(navigator.userAgent);

const MESSAGES: Record<string, (detail: string) => string> = {
  noVault: () => "フォルダが開かれていません。",
  invalidPath: (p) => `この名前は使えません: ${p}`,
  notFound: (p) => `ノートが見つかりません: ${p}`,
  alreadyExists: (p) => `同じ名前のノートがあります: ${p}`,
  notUtf8: (p) => `UTF-8ではないため開けません: ${p}`,
  io: (m) => `ファイルを読み書きできません: ${m}`,
};

function describe(e: unknown): string {
  const { kind, message } = (e ?? {}) as { kind?: string; message?: string };
  return (kind && MESSAGES[kind]?.(message ?? "")) || message || String(e);
}

let notes: string[] = [];
const editor = new Editor($("editor"), () => session.changed());
const session = new NoteSession(
  {
    read: (path) => invoke("read_note", { path }),
    write: (path, content, expected) =>
      invoke<WriteOutcome>("write_note", { path, content, expected }),
    create: (path, content) => invoke("create_note", { path, content }),
  },
  editor,
  showState,
);

type Action = [label: string, run: () => unknown];

function showBanner(text: string, actions: Action[] = [["閉じる", () => {}]]): void {
  $("banner-text").textContent = text;
  $("banner-actions").replaceChildren(
    ...actions.map(([label, run]) => {
      const button = document.createElement("button");
      button.textContent = label;
      button.onclick = () => {
        hideBanner();
        void attempt(run);
      };
      return button;
    }),
  );
  $("banner").hidden = false;
}

function hideBanner(): void {
  $("banner").hidden = true;
}

/** Runs something the user asked for and reports failures instead of dropping them. */
async function attempt(run: () => unknown): Promise<void> {
  try {
    await run();
  } catch (e) {
    showBanner(describe(e));
  }
}

let lastState: SaveState = "clean";

function showState(state: SaveState, error?: unknown): void {
  const labels = { clean: "", dirty: "編集中", conflict: "競合", error: "未保存" };
  $("status").textContent = labels[state];
  if (state === "conflict") {
    showBanner("このノートは他のアプリで変更または削除されました。", [
      ["編集中の内容を別名で保存", async () => {
        await session.keepAsCopy();
        await reloadList();
      }],
      ["ディスクの内容を読み込む", async () => {
        await session.takeDisk();
        await reloadList();
      }],
    ]);
  } else if (state === "error") {
    showBanner(`保存できませんでした。${describe(error)}`, [["再試行", () => session.flush()]]);
  } else if (state === "clean" && lastState !== "clean" && lastState !== "dirty") {
    hideBanner();
  }
  lastState = state;
  showCurrent();
}

function showCurrent(): void {
  const { path } = session;
  document.body.classList.toggle("has-note", path !== null);
  $("title").textContent = path?.replace(/\.md$/i, "") ?? "";
  for (const el of document.querySelectorAll<HTMLElement>("#tree [data-path]")) {
    el.toggleAttribute("aria-current", el.dataset.path === path);
  }
}

type Folder = { folders: Map<string, Folder>; files: string[] };

function renderTree(): void {
  const closed = new Set(
    [...document.querySelectorAll<HTMLElement>("#tree details:not([open])")].map((d) => d.dataset.folder),
  );
  const root: Folder = { folders: new Map(), files: [] };
  for (const path of notes) {
    let folder = root;
    for (const part of path.split("/").slice(0, -1)) {
      let next = folder.folders.get(part);
      if (!next) folder.folders.set(part, (next = { folders: new Map(), files: [] }));
      folder = next;
    }
    folder.files.push(path);
  }
  const render = (folder: Folder, prefix: string): HTMLElement[] => [
    ...[...folder.folders].map(([name, child]) => {
      const details = document.createElement("details");
      details.dataset.folder = `${prefix}${name}/`;
      details.open = !closed.has(details.dataset.folder);
      const summary = document.createElement("summary");
      summary.textContent = name;
      details.append(summary, ...render(child, details.dataset.folder));
      return details;
    }),
    ...folder.files.map((path) => {
      const button = document.createElement("button");
      button.dataset.path = path;
      button.textContent = path.split("/").at(-1)!.replace(/\.md$/i, "");
      button.onclick = () => attempt(() => openNote(path));
      return button;
    }),
  ];
  $("tree").replaceChildren(...render(root, ""));
  $("empty").textContent = notes.length ? "ノートを選んでください" : "まだノートがありません";
  showCurrent();
}

async function reloadList(): Promise<void> {
  const next = await invoke<string[]>("list_notes");
  if (next.join("\0") === notes.join("\0") && $("tree").childElementCount) return showCurrent();
  notes = next;
  renderTree();
}

async function openNote(path: string): Promise<void> {
  if (await session.open(path)) toggleSidebar(false);
}

async function showVault(root: string | null): Promise<void> {
  document.body.classList.toggle("has-vault", root !== null);
  if (root === null) return;
  $("vault-name").textContent = isMobile ? "ノート" : (root.split(/[\\/]/).filter(Boolean).at(-1) ?? root);
  $("vault-name").title = root;
  notes = [];
  $("tree").replaceChildren();
  await reloadList();
}

async function pickVault(): Promise<void> {
  // Close first, so nothing typed in the old vault can land in the new one.
  const previous = session.path;
  if (!(await session.close())) return;
  const root = await invoke<string | null>("pick_vault");
  if (root !== null) await showVault(root);
  else if (previous !== null) await session.open(previous);
}

function toggleSidebar(open?: boolean): void {
  document.body.classList.toggle("sidebar-open", open);
}

const newForm = $<HTMLFormElement>("new-form");
const newName = $<HTMLInputElement>("new-name");

function startNewNote(): void {
  if (!document.body.classList.contains("has-vault")) return;
  toggleSidebar(true);
  newForm.hidden = false;
  newName.value = "";
  newName.focus();
}

// A form submit, unlike keydown, already leaves out the Enter that confirms a kana
// conversion, while still accepting Enter in Android's always-composing keyboards.
newForm.addEventListener("submit", (e) => {
  e.preventDefault();
  const name = newName.value.trim();
  if (!name) return;
  void attempt(async () => {
    const path = /\.md$/i.test(name) ? name : `${name}.md`;
    await invoke("create_note", { path, content: "" });
    newForm.hidden = true;
    await reloadList();
    await openNote(path);
    editor.focus();
  });
});
newName.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && !e.isComposing) newForm.hidden = true;
});
newName.addEventListener("blur", () => (newForm.hidden = true));

$("new").onclick = startNewNote;
$("menu").onclick = () => toggleSidebar();
$("scrim").onclick = () => toggleSidebar(false);
$("pick").onclick = $("vault-name").onclick = () => {
  if (!isMobile) void attempt(pickVault);
};

window.addEventListener("keydown", (e) => {
  if (!(e.ctrlKey || e.metaKey) || e.isComposing) return;
  const run = { n: startNewNote, s: () => session.flush() }[e.key.toLowerCase()];
  if (!run) return;
  e.preventDefault();
  void attempt(run);
});

// Other programs edit the vault too: save when leaving, look again when coming back.
window.addEventListener("blur", () => void session.flush());
window.addEventListener("focus", () => {
  if (document.body.classList.contains("has-vault")) {
    void attempt(async () => {
      await session.refresh();
      await reloadList();
    });
  }
});
document.addEventListener("visibilitychange", () => {
  if (document.hidden) void session.flush();
});

if (!isMobile) {
  const win = getCurrentWindow();
  void win.onCloseRequested(async (event) => {
    if ((await session.flush()) === "clean") return;
    event.preventDefault();
    showBanner("保存できていない内容があります。", [
      ["別名で保存して閉じる", async () => {
        await session.keepAsCopy();
        await win.destroy();
      }],
      ["保存せずに閉じる", () => win.destroy()],
      ["戻る", () => {}],
    ]);
  });
}

void attempt(async () => showVault(await invoke<string | null>("restore_vault")));
