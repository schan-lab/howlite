import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Editor } from "./editor.ts";
import { describe } from "./errors.ts";
import { NoteSession, type SaveState, type WriteOutcome } from "./session.ts";
import { SyncController, type Report, type SyncState } from "./sync.ts";
import { SyncDialog } from "./syncDialog.ts";
import "./styles.css";

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const isMobile = /Android|iPhone|iPad/.test(navigator.userAgent);

let notes: string[] = [];
/** Goes up whenever another folder is shown. */
let vaultTurn = 0;
let pickingVault = false;
let lastEdit = 0;
const editor = new Editor($("editor"), () => {
  lastEdit = Date.now();
  session.changed();
  sync.edited();
});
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

/** "keep" is the choice that loses nothing, "lose" one that may. */
type Action = [label: string, run: () => unknown, kind?: "keep" | "lose"];

function showBanner(text: string, actions: Action[] = [["閉じる", () => {}]]): void {
  $("banner-text").textContent = text;
  $("banner-actions").replaceChildren(
    ...actions.map(([label, run, kind]) => {
      const button = document.createElement("button");
      button.textContent = label;
      if (kind) button.dataset.kind = kind;
      button.onclick = () => {
        hideBanner();
        void attempt(run);
      };
      return button;
    }),
  );
  $("banner").hidden = false;
  // On narrow screens the note list would cover it. Do not interrupt naming a note, though.
  if (newForm.hidden) toggleSidebar(false);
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
  $("status").dataset.state = state;
  if (state === "conflict") {
    showBanner("このノートは他のアプリで変更または削除されました。", [
      ["編集中の内容を別名で保存", async () => {
        await session.keepAsCopy();
        await reloadList();
      }, "keep"],
      ["ディスクの内容を読み込む", async () => {
        await session.takeDisk();
        await reloadList();
      }, "lose"],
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
  const parts = path?.replace(/\.md$/i, "").split("/") ?? [];
  const name = document.createElement("b");
  name.textContent = parts.pop() ?? "";
  const folders = document.createElement("span");
  folders.textContent = parts.map((part) => `${part} / `).join("");
  $("title").replaceChildren(folders, name);
  $("title").title = path ?? "";
  for (const el of document.querySelectorAll<HTMLElement>("#tree [data-path]")) {
    if (el.dataset.path === path) el.setAttribute("aria-current", "page");
    else el.removeAttribute("aria-current");
  }
}

const sync = new SyncController({
  prepare: async () =>
    document.body.classList.contains("has-vault") && (await session.flush()) === "clean",
  round: (allowDeletions) => {
    const now = new Date();
    const pad = (n: number) => String(n).padStart(2, "0");
    const today = `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}`;
    return invoke<Report | null>("sync_now", { allowDeletions, today });
  },
  finish: async (report) => {
    const vault = vaultTurn;
    await session.refresh();
    await reloadList();
    if (vault === vaultTurn && report?.conflictCopies.length) {
      showBanner(
        `他の端末と同じ箇所を編集していたため、こちらの内容を別のノートに残しました: ${report.conflictCopies.join("、")}`,
      );
    }
  },
  isBusy: () => pickingVault || editor.isComposing() || Date.now() - lastEdit < 5000,
  onState: showSync,
});
const syncDialog = new SyncDialog(() => void attempt(() => sync.now()));

function showSync(state: SyncState): void {
  const button = $("sync");
  button.title = "";
  switch (state.kind) {
    case "off":
      button.textContent = "GitHubと同期する…";
      break;
    case "syncing":
      button.textContent = "同期しています…";
      break;
    case "synced": {
      const time = state.at.toLocaleTimeString("ja-JP", { hour: "2-digit", minute: "2-digit" });
      const held = state.skipped.length;
      button.textContent = `同期済み ${time}${held ? `（${held}件は保留）` : ""}`;
      button.title = state.skipped.join("\n");
      break;
    }
    case "offline":
      button.textContent = "オフライン（あとで同期します）";
      break;
    case "login":
      button.textContent = "再ログインが必要です";
      break;
    case "error":
      button.textContent = "同期できませんでした";
      button.title = state.message;
      break;
    case "confirm":
      button.textContent = "削除の確認待ち";
      confirmDeletions(state.onDisk, state.onGithub);
      break;
  }
}

function confirmDeletions(onDisk: number, onGithub: number): void {
  const parts = [
    onGithub && `この端末で消えた${onGithub}件をGitHubからも削除`,
    onDisk && `GitHubで消えた${onDisk}件をこの端末からも削除`,
  ].filter(Boolean);
  showBanner(`多くのノートが削除されるため、同期を止めています。続けると、${parts.join("し、")}します。`, [
    ["今はしない", () => {}, "keep"],
    ["削除を同期する", () => sync.now(true), "lose"],
  ]);
}

$("sync").onclick = () => {
  const { state } = sync;
  if (state.kind === "confirm") confirmDeletions(state.onDisk, state.onGithub);
  else if (state.kind === "error") {
    showBanner(state.message, [
      ["もう一度同期する", () => sync.now()],
      ["設定を開く", () => syncDialog.open()],
      ["閉じる", () => {}],
    ]);
  } else void attempt(() => syncDialog.open(state.kind === "login"));
};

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
  const render = (folder: Folder, prefix: string, depth: number): HTMLElement[] => [
    ...[...folder.folders].map(([name, child]) => {
      const details = document.createElement("details");
      details.dataset.folder = `${prefix}${name}/`;
      details.open = !closed.has(details.dataset.folder);
      const summary = document.createElement("summary");
      summary.textContent = name;
      summary.style.setProperty("--depth", `${depth}`);
      details.append(summary, ...render(child, details.dataset.folder, depth + 1));
      return details;
    }),
    ...folder.files.map((path) => {
      const button = document.createElement("button");
      button.dataset.path = path;
      button.style.setProperty("--depth", `${depth}`);
      button.textContent = path.split("/").at(-1)!.replace(/\.md$/i, "");
      button.onclick = () => attempt(() => openNote(path));
      return button;
    }),
  ];
  $("tree").replaceChildren(...render(root, "", 0));
  $("empty-text").textContent = notes.length ? "ノートを選んでください" : "まだノートがありません";
  $("empty-new").hidden = notes.length > 0;
  $("empty").hidden = false;
  showCurrent();
}

async function reloadList(): Promise<void> {
  const vault = vaultTurn;
  let next;
  try {
    next = await invoke<string[]>("list_notes");
  } catch (e) {
    if (vault !== vaultTurn) return;
    throw e;
  }
  // A late answer about the folder that was open before.
  if (vault !== vaultTurn) return;
  if (next.join("\0") === notes.join("\0") && $("tree").childElementCount) return showCurrent();
  notes = next;
  renderTree();
}

async function openNote(path: string): Promise<void> {
  if (await session.open(path)) toggleSidebar(false);
}

async function showVault(root: string | null): Promise<void> {
  vaultTurn++;
  document.body.classList.toggle("has-vault", root !== null);
  document.body.classList.toggle("no-vault", root === null);
  if (root === null) return;
  // Whatever it said was about the folder before.
  hideBanner();
  // Until the list is read, nothing is known about the notes.
  $("empty").hidden = true;
  $("vault-name").textContent = isMobile ? "ノート" : (root.split(/[\\/]/).filter(Boolean).at(-1) ?? root);
  $("vault-name").title = root;
  notes = [];
  $("tree").replaceChildren();
  sync.stop();
  await reloadList();
  void attempt(() => sync.now());
}

async function pickVault(): Promise<void> {
  pickingVault = true;
  try {
    // Close first, so nothing typed in the old vault can land in the new one.
    const previous = session.path;
    if (!(await session.close())) return;
    const root = await invoke<string | null>("pick_vault");
    if (root !== null) await showVault(root);
    else if (previous !== null) await session.open(previous);
  } finally {
    pickingVault = false;
  }
}

function toggleSidebar(open?: boolean): void {
  document.body.classList.toggle("sidebar-open", open);
}

const newForm = $<HTMLFormElement>("new-form");
const newName = $<HTMLInputElement>("new-name");
const newError = $("new-error");

function startNewNote(): void {
  if (!document.body.classList.contains("has-vault")) return;
  toggleSidebar(true);
  newForm.hidden = false;
  newName.value = "";
  newError.textContent = "";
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
    try {
      await invoke("create_note", { path, content: "" });
    } catch (e) {
      if (newForm.hidden) showBanner(describe(e));
      // Next to the name, which is what has to change. If it already has, this is old news.
      else if (newName.value.trim() === name) newError.textContent = describe(e);
      return;
    }
    newForm.hidden = true;
    await reloadList();
    await openNote(path);
    editor.focus();
  });
});
newName.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && !e.isComposing) newForm.hidden = true;
});
newName.addEventListener("input", () => (newError.textContent = ""));
newName.addEventListener("blur", () => (newForm.hidden = true));

$("new").onclick = $("empty-new").onclick = startNewNote;
$("menu").onclick = () => toggleSidebar();
$("scrim").onclick = () => toggleSidebar(false);
$<HTMLButtonElement>("vault-name").disabled = isMobile;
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
    const vault = vaultTurn;
    void attempt(async () => {
      await session.refresh();
      await reloadList();
      // Closing the folder picker also gets here, and a new folder syncs by itself.
      if (vault === vaultTurn && sync.state.kind !== "off") await sync.background();
    });
  }
});
document.addEventListener("visibilitychange", () => {
  if (document.hidden) void session.flush();
  // Phones may stop the app soon, so push now rather than after the usual pause.
  if (document.hidden && isMobile && sync.state.kind !== "off") void attempt(() => sync.now());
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
      }, "keep"],
      ["保存せずに閉じる", () => win.destroy(), "lose"],
      ["戻る", () => {}],
    ]);
  });
}

async function start(): Promise<void> {
  let root: string | null = null;
  let problem = "ノートを開けませんでした。";
  try {
    root = await invoke<string | null>("restore_vault");
  } catch (e) {
    problem = describe(e);
    if (!isMobile) showBanner(problem);
  }
  // Phones have no folder to pick, so trying again is the only way on.
  if (isMobile && root === null) showBanner(problem, [["再試行", start]]);
  else await showVault(root);
}
void attempt(start);
