import assert from "node:assert/strict";
import { test } from "node:test";
import { detectEol, toDisk } from "../src/eol.ts";
import { NoteSession, conflictCopyPath, type SaveState } from "../src/session.ts";

function setup(files: Record<string, string>) {
  const disk = new Map(Object.entries(files));
  const screen = { text: "", composing: false };
  const states: SaveState[] = [];
  const hooks: { beforeRead?: () => void; beforeWrite?: () => void } = {};
  const backend = {
    async read(path: string) {
      await null;
      hooks.beforeRead?.();
      const content = disk.get(path);
      if (content === undefined) throw { kind: "notFound" };
      return { content, hash: content };
    },
    async write(path: string, content: string, expected: string) {
      await null;
      hooks.beforeWrite?.();
      if (disk.get(path) !== expected) return { status: "conflict" as const };
      disk.set(path, content);
      return { status: "saved" as const, hash: content };
    },
    async create(path: string, content: string) {
      if (disk.has(path)) throw { kind: "alreadyExists" };
      disk.set(path, content);
      return content;
    },
  };
  const session = new NoteSession(
    backend,
    {
      getText: () => screen.text,
      setText: (t) => void (screen.text = t.replaceAll("\r\n", "\n")),
      clear: () => void (screen.text = ""),
      isComposing: () => screen.composing,
    },
    (s) => states.push(s),
  );
  const type = (text: string) => {
    screen.text = text;
    session.changed();
  };
  return { disk, screen, states, hooks, session, type };
}

test("switching notes saves the old one first", async () => {
  const t = setup({ "a.md": "a", "b.md": "b" });
  await t.session.open("a.md");
  t.type("a2");
  assert.equal(await t.session.open("b.md"), true);
  assert.equal(t.disk.get("a.md"), "a2");
  assert.equal(t.screen.text, "b");
});

test("typing while another note loads goes to the old note", async () => {
  const t = setup({ "a.md": "a", "b.md": "b" });
  await t.session.open("a.md");
  t.hooks.beforeRead = () => {
    t.hooks.beforeRead = undefined;
    t.type("late");
  };
  await t.session.open("b.md");
  assert.equal(t.disk.get("a.md"), "late");
  assert.equal(t.disk.get("b.md"), "b");
});

test("typing during a save is saved too", async () => {
  const t = setup({ "a.md": "a" });
  await t.session.open("a.md");
  t.type("one");
  t.hooks.beforeWrite = () => {
    t.hooks.beforeWrite = undefined;
    t.type("two");
  };
  assert.equal(await t.session.flush(), "clean");
  assert.equal(t.disk.get("a.md"), "two");
});

test("the last clicked note wins", async () => {
  const t = setup({ "a.md": "a", "b.md": "b" });
  const [first, second] = await Promise.all([t.session.open("a.md"), t.session.open("b.md")]);
  assert.deepEqual([first, second], [false, true]);
  assert.equal(t.session.path, "b.md");
});

test("a note that cannot be read is only reported while someone waits for it", async () => {
  const t = setup({});
  await assert.rejects(t.session.open("gone.md"), { kind: "notFound" });
  const late = t.session.open("gone.md");
  await t.session.close();
  assert.equal(await late, false);
});

test("a conflict blocks switching and closing, and loses neither side", async () => {
  const t = setup({ "a.md": "a", "b.md": "b" });
  await t.session.open("a.md");
  t.type("mine");
  t.disk.set("a.md", "theirs");
  assert.equal(await t.session.open("b.md"), false);
  assert.equal(await t.session.close(), false);
  assert.equal(t.screen.text, "mine");
  assert.equal(t.states.at(-1), "conflict");

  const copy = await t.session.keepAsCopy(new Date(2026, 0, 2, 3, 4, 5));
  assert.equal(copy, "a (conflict 2026-01-02 030405).md");
  assert.equal(t.disk.get("a.md"), "theirs");
  assert.equal(t.disk.get(copy), "mine");
  assert.equal(await t.session.open("b.md"), true);
});

test("refresh shows outside edits but never touches unsaved or composing text", async () => {
  const t = setup({ "a.md": "a" });
  await t.session.open("a.md");
  t.disk.set("a.md", "outside");
  t.screen.composing = true;
  await t.session.refresh();
  assert.equal(t.screen.text, "a");
  t.screen.composing = false;
  await t.session.refresh();
  assert.equal(t.screen.text, "outside");

  t.type("mine");
  t.disk.set("a.md", "outside 2");
  await t.session.refresh();
  assert.equal(t.screen.text, "mine");
});

test("a note deleted elsewhere stays on screen until the user decides", async () => {
  const t = setup({ "a.md": "a" });
  await t.session.open("a.md");
  t.disk.delete("a.md");
  await t.session.refresh();
  assert.equal(t.screen.text, "a");
  assert.equal(t.states.at(-1), "conflict");
  await t.session.takeDisk();
  assert.equal(t.session.path, null);
});

test("CRLF files stay CRLF", async () => {
  const t = setup({ "a.md": "1\r\n2\r\n" });
  await t.session.open("a.md");
  t.type("1\n2\n3");
  await t.session.flush();
  assert.equal(t.disk.get("a.md"), "1\r\n2\r\n3");
});

test("eol detection", () => {
  assert.equal(detectEol("a\nb"), "lf");
  assert.equal(detectEol("\r\na\r\n\r\n"), "crlf");
  for (const mixed of ["a\r\nb\n", "\na\r\n", "a\rb", "a\r\r\n"]) assert.equal(detectEol(mixed), "mixed");
  assert.equal(toDisk("a\nb", "crlf"), "a\r\nb");
  assert.equal(toDisk("a\r\nb\n", "mixed"), "a\r\nb\n");
  assert.equal(conflictCopyPath("x/y.MD", new Date(2026, 10, 12, 13, 14, 15)), "x/y (conflict 2026-11-12 131415).md");
});
