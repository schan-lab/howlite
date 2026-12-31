import assert from "node:assert/strict";
import { test } from "node:test";
import { SyncController, type Report } from "../src/sync.ts";

const EMPTY: Report = { downloaded: 0, uploaded: 0, conflictCopies: [], skipped: [] };

function setup(t: { mock: { timers: { enable(o: object): void } } }, answers: unknown[]) {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const log: string[] = [];
  const env = { busy: false, savable: true, finishFails: false };
  const sync = new SyncController({
    prepare: async () => env.savable,
    round: async (allow) => {
      log.push(allow ? "round!" : "round");
      const answer = answers.length > 1 ? answers.shift() : answers[0];
      if (answer && typeof answer === "object" && "kind" in answer) throw answer;
      return answer as Report | null;
    },
    finish: async () => {
      log.push("finish");
      if (env.finishFails) throw { kind: "io", message: "list failed" };
    },
    isBusy: () => env.busy,
    onState: () => {},
  });
  return { sync, log, env };
}
const settle = () => new Promise((r) => setImmediate(r));

test("an unconnected vault stays quiet", async (t) => {
  const { sync, log } = setup(t, [null]);
  await sync.now();
  sync.edited();
  t.mock.timers.tick(1e6);
  await settle();
  assert.deepEqual(log, ["round"]);
  assert.equal(sync.state.kind, "off");
});

test("nothing is synced while saving is blocked", async (t) => {
  const { sync, log, env } = setup(t, [EMPTY]);
  env.savable = false;
  await sync.now();
  assert.deepEqual(log, []);
});

test("editing postpones the round until typing stops", async (t) => {
  const { sync, log, env } = setup(t, [EMPTY]);
  await sync.now();
  log.length = 0;
  sync.edited();
  t.mock.timers.tick(14_000);
  sync.edited();
  env.busy = true;
  t.mock.timers.tick(15_000);
  await settle();
  assert.deepEqual(log, []);
  env.busy = false;
  t.mock.timers.tick(15_000);
  await settle();
  assert.deepEqual(log, ["round", "finish"]);
});

test("offline retries by itself", async (t) => {
  const { sync } = setup(t, [{ kind: "offline" }, EMPTY]);
  await sync.now();
  assert.equal(sync.state.kind, "offline");
  t.mock.timers.tick(60_000);
  await settle();
  assert.equal(sync.state.kind, "synced");
});

test("a connected vault syncs every minute", async (t) => {
  const { sync, log } = setup(t, [EMPTY]);
  await sync.now();
  for (let i = 0; i < 3; i++) {
    t.mock.timers.tick(60_000);
    await settle();
  }
  assert.equal(log.filter((l) => l === "round").length, 4);
});

test("a failed screen update does not end periodic syncing", async (t) => {
  const { sync, log, env } = setup(t, [EMPTY]);
  env.finishFails = true;
  await sync.now().catch(() => {});
  assert.equal(sync.state.kind, "error");
  env.finishFails = false;
  t.mock.timers.tick(60_000);
  await settle();
  assert.equal(log.filter((l) => l === "round").length, 2);
  assert.equal(sync.state.kind, "synced");
});

test("mass deletions wait for an explicit yes", async (t) => {
  const { sync, log } = setup(t, [{ kind: "confirmDeletions", onDisk: 0, onGithub: 9 }, EMPTY]);
  await sync.now();
  assert.deepEqual(sync.state, { kind: "confirm", onDisk: 0, onGithub: 9 });
  await sync.background();
  assert.equal(log.filter((l) => l.startsWith("round")).length, 1);
  await sync.now(true);
  assert.deepEqual(log.at(-2), "round!");
  assert.equal(sync.state.kind, "synced");
});

/** A round that ends only when told to, as when the folder is switched meanwhile. */
function setupSlow(t: { mock: { timers: { enable(o: object): void } } }) {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const rounds: { resolve(r: Report | null): void; reject(e: unknown): void }[] = [];
  const states: string[] = [];
  const log: string[] = [];
  const sync = new SyncController({
    prepare: async () => true,
    round: () => new Promise((resolve, reject) => rounds.push({ resolve, reject })),
    finish: async () => void log.push("finish"),
    isBusy: () => false,
    onState: (s) => states.push(s.kind),
  });
  return { sync, rounds, states, log };
}

test("a new folder does not see how the old folder's round ended", async (t) => {
  for (const end of ["resolve", "reject"] as const) {
    const { sync, rounds, states, log } = setupSlow(t);
    void sync.now();
    await settle();
    sync.stop();
    states.length = 0;
    if (end === "resolve") rounds[0].resolve(EMPTY);
    else rounds[0].reject({ kind: "remote", message: "old folder" });
    await settle();
    assert.deepEqual(states, []);
    assert.deepEqual(log, []);
    t.mock.timers.tick(1e6);
    await settle();
    assert.equal(rounds.length, 1);
    t.mock.timers.reset();
  }
});

test("a new folder gets its own round while the old one is still running", async (t) => {
  const { sync, rounds } = setupSlow(t);
  void sync.now();
  await settle();
  sync.stop();
  const second = sync.now();
  await settle();
  assert.equal(rounds.length, 2);
  rounds[0].reject({ kind: "offline" });
  await settle();
  assert.equal(sync.state.kind, "syncing");
  // The old round's end must not make room for a second one either.
  void sync.now();
  await settle();
  assert.equal(rounds.length, 2);
  rounds[1].resolve(EMPTY);
  await second;
  assert.equal(sync.state.kind, "synced");
});
