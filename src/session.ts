import { detectEol, toDisk, type Eol } from "./eol.ts";

/** The open note and its saving. Knows nothing about the DOM or Tauri. */

export type WriteOutcome = { status: "saved"; hash: string } | { status: "conflict" };

export interface Backend {
  read(path: string): Promise<{ content: string; hash: string }>;
  write(path: string, content: string, expected: string): Promise<WriteOutcome>;
  create(path: string, content: string): Promise<string>;
}

export interface Surface {
  getText(): string;
  /** Must not report a change. */
  setText(text: string, eol: Eol, keepCursor: boolean): void;
  clear(): void;
  isComposing(): boolean;
}

export type SaveState = "clean" | "dirty" | "conflict" | "error";

const AUTOSAVE_MS = 800;

export function isNotFound(e: unknown): boolean {
  return (e as { kind?: string } | null)?.kind === "notFound";
}

export function conflictCopyPath(path: string, now: Date): string {
  const p = (n: number) => String(n).padStart(2, "0");
  const day = `${now.getFullYear()}-${p(now.getMonth() + 1)}-${p(now.getDate())}`;
  const time = `${p(now.getHours())}${p(now.getMinutes())}${p(now.getSeconds())}`;
  return path.replace(/\.md$/i, ` (conflict ${day} ${time}).md`);
}

export class NoteSession {
  path: string | null = null;
  private hash = "";
  private eol: Eol = "lf";
  private dirty = false;
  private saving: Promise<SaveState> | null = null;
  private timer: ReturnType<typeof setTimeout> | undefined;
  private navigation = 0;
  private backend: Backend;
  private surface: Surface;
  private onState: (state: SaveState, error?: unknown) => void;

  constructor(
    backend: Backend,
    surface: Surface,
    onState: (state: SaveState, error?: unknown) => void,
  ) {
    this.backend = backend;
    this.surface = surface;
    this.onState = onState;
  }

  changed(): void {
    if (this.path === null) return;
    this.dirty = true;
    this.onState("dirty");
    this.schedule();
  }

  private schedule(): void {
    clearTimeout(this.timer);
    this.timer = setTimeout(() => {
      // Half-converted kana is not worth saving; wait for the commit.
      if (this.surface.isComposing()) this.schedule();
      else void this.flush();
    }, AUTOSAVE_MS);
  }

  /** Saves everything typed so far. Resolves to "clean" when nothing is left unsaved. */
  flush(): Promise<SaveState> {
    clearTimeout(this.timer);
    this.saving ??= this.saveAll().finally(() => {
      this.saving = null;
    });
    return this.saving;
  }

  private async saveAll(): Promise<SaveState> {
    while (this.dirty && this.path !== null) {
      this.dirty = false;
      try {
        const text = toDisk(this.surface.getText(), this.eol);
        const result = await this.backend.write(this.path, text, this.hash);
        if (result.status === "conflict") {
          this.dirty = true;
          this.onState("conflict");
          return "conflict";
        }
        this.hash = result.hash;
      } catch (e) {
        this.dirty = true;
        this.onState("error", e);
        return "error";
      }
    }
    this.onState("clean");
    return "clean";
  }

  /** Switches notes. Returns false if unsaved text would be lost or a newer switch won. */
  async open(path: string): Promise<boolean> {
    const navigation = ++this.navigation;
    for (;;) {
      if ((await this.flush()) !== "clean") return false;
      let note;
      try {
        note = await this.backend.read(path);
      } catch (e) {
        // Nobody is waiting for this note any more.
        if (navigation !== this.navigation) return false;
        throw e;
      }
      if (navigation !== this.navigation) return false;
      // Typing may have continued in the old note while the new one was loading.
      if (this.dirty || this.saving) continue;
      this.show(path, note, false);
      return true;
    }
  }

  async close(): Promise<boolean> {
    this.navigation++;
    if ((await this.flush()) !== "clean") return false;
    this.reset();
    return true;
  }

  /** Picks up edits made by other programs, unless the user is in the middle of something. */
  async refresh(): Promise<void> {
    const { path, hash } = this;
    if (path === null || this.busy()) return;
    let note;
    try {
      note = await this.backend.read(path);
    } catch (e) {
      // Keep the text on screen: it may be the only copy left.
      if (isNotFound(e) && this.path === path && !this.busy()) {
        this.dirty = true;
        this.onState("conflict");
      }
      return;
    }
    if (this.path !== path || this.hash !== hash || this.busy() || note.hash === hash) return;
    this.show(path, note, true);
  }

  /** Conflict resolution: drop the text on screen and take what is on disk. */
  async takeDisk(): Promise<void> {
    if (this.path === null) return;
    const path = this.path;
    try {
      this.show(path, await this.backend.read(path), true);
    } catch (e) {
      if (!isNotFound(e)) throw e;
      this.reset();
    }
  }

  /** Conflict resolution: move the text on screen to a new note and leave the disk alone. */
  async keepAsCopy(now = new Date()): Promise<string> {
    if (this.path === null) throw new Error("no open note");
    const copy = conflictCopyPath(this.path, now);
    const text = this.surface.getText();
    this.hash = await this.backend.create(copy, toDisk(text, this.eol));
    this.path = copy;
    this.dirty = this.surface.getText() !== text;
    if (this.dirty) this.schedule();
    this.onState(this.dirty ? "dirty" : "clean");
    return copy;
  }

  private busy(): boolean {
    return this.dirty || this.saving !== null || this.surface.isComposing();
  }

  private show(path: string, note: { content: string; hash: string }, keepCursor: boolean): void {
    clearTimeout(this.timer);
    this.path = path;
    this.hash = note.hash;
    this.eol = detectEol(note.content);
    this.dirty = false;
    this.surface.setText(note.content, this.eol, keepCursor);
    this.onState("clean");
  }

  private reset(): void {
    clearTimeout(this.timer);
    this.path = null;
    this.dirty = false;
    this.surface.clear();
    this.onState("clean");
  }
}
