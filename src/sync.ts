import { asAppError, describe } from "./errors.ts";

/** Decides when to sync and what to tell the user. Knows nothing about the DOM. */

export interface Report {
  downloaded: number;
  uploaded: number;
  conflictCopies: string[];
  skipped: string[];
}

export type SyncState =
  | { kind: "off" }
  | { kind: "syncing" }
  | { kind: "synced"; at: Date; skipped: string[] }
  | { kind: "offline" }
  | { kind: "login" }
  | { kind: "confirm"; onDisk: number; onGithub: number }
  | { kind: "error"; message: string };

export interface SyncDeps {
  /** Saves open edits. False if that is not possible right now. */
  prepare(): Promise<boolean>;
  /** One round; null if the vault is not connected. */
  round(allowDeletions: boolean): Promise<Report | null>;
  /** Shows what changed on disk. */
  finish(report: Report | null): Promise<void>;
  /** True while the user is typing; background rounds wait. */
  isBusy(): boolean;
  onState(state: SyncState): void;
}

const AFTER_EDIT_MS = 15_000;
const POLL_MS = 60_000;

export class SyncController {
  state: SyncState = { kind: "off" };
  private running: Promise<void> | null = null;
  private timer: ReturnType<typeof setTimeout> | undefined;
  private deps: SyncDeps;

  constructor(deps: SyncDeps) {
    this.deps = deps;
  }

  /** Call on every edit: syncs once typing has paused. */
  edited(): void {
    if (this.state.kind !== "off") this.schedule(AFTER_EDIT_MS);
  }

  stop(): void {
    clearTimeout(this.timer);
    this.set({ kind: "off" });
  }

  /** A round nobody asked for. Never interrupts, never repeats a question. */
  async background(): Promise<void> {
    if (this.state.kind === "confirm" || this.state.kind === "login") return;
    if (this.deps.isBusy()) return this.schedule(AFTER_EDIT_MS);
    await this.now();
  }

  now(allowDeletions = false): Promise<void> {
    clearTimeout(this.timer);
    this.running ??= this.run(allowDeletions).finally(() => {
      this.running = null;
    });
    return this.running;
  }

  private async run(allowDeletions: boolean): Promise<void> {
    const before = this.state;
    if (!(await this.deps.prepare())) return this.schedule(AFTER_EDIT_MS);
    this.set({ kind: "syncing" });
    let next: SyncState;
    let report: Report | null = null;
    try {
      report = await this.deps.round(allowDeletions);
      next = report
        ? { kind: "synced", at: new Date(), skipped: report.skipped }
        : { kind: "off" };
    } catch (e) {
      const error = asAppError(e);
      if (error.kind === "offline") next = { kind: "offline" };
      else if (error.kind === "auth") next = { kind: "login" };
      else if (error.kind === "confirmDeletions") {
        next = { kind: "confirm", onDisk: error.onDisk ?? 0, onGithub: error.onGithub ?? 0 };
      } else next = { kind: "error", message: describe(e) };
    }
    // Even a failed round may already have changed notes on disk.
    if (next.kind !== "off" || before.kind !== "off") {
      try {
        await this.deps.finish(report);
      } catch (e) {
        // Must not escape: the next round is only scheduled below. A state that already
        // needs the user's attention matters more than this.
        if (next.kind === "synced") next = { kind: "error", message: describe(e) };
      }
    }
    this.set(next);
    if (next.kind !== "off") this.schedule(POLL_MS);
  }

  private schedule(ms: number): void {
    clearTimeout(this.timer);
    this.timer = setTimeout(() => void this.background(), ms);
  }

  private set(state: SyncState): void {
    this.state = state;
    this.deps.onState(state);
  }
}
