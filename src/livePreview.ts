import { syntaxTree } from "@codemirror/language";
import { StateEffect, type EditorState, type Range } from "@codemirror/state";
import {
  Decoration,
  EditorView,
  ViewPlugin,
  WidgetType,
  type DecorationSet,
  type ViewUpdate,
} from "@codemirror/view";

/**
 * Formats Markdown in place: syntax marks are hidden until the cursor touches
 * the element they belong to. The document itself is never changed.
 */

const recompute = StateEffect.define<null>();

class Bullet extends WidgetType {
  eq() {
    return true;
  }
  toDOM() {
    const el = document.createElement("span");
    el.className = "md-bullet";
    el.textContent = "•";
    return el;
  }
}

class Checkbox extends WidgetType {
  checked: boolean;
  constructor(checked: boolean) {
    super();
    this.checked = checked;
  }
  eq(other: Checkbox) {
    return other.checked === this.checked;
  }
  toDOM(view: EditorView) {
    const el = document.createElement("input");
    el.type = "checkbox";
    el.className = "md-checkbox";
    el.checked = this.checked;
    el.addEventListener("mousedown", (e) => e.preventDefault());
    el.addEventListener("click", (e) => {
      e.preventDefault();
      const from = view.posAtDOM(el);
      view.dispatch({ changes: { from: from + 1, to: from + 2, insert: this.checked ? " " : "x" } });
    });
    return el;
  }
  ignoreEvent() {
    return true;
  }
}

const hidden = Decoration.replace({});
const bullet = Decoration.replace({ widget: new Bullet() });
const done = Decoration.mark({ class: "md-done" });
const inlineClass: Record<string, Decoration> = {
  Emphasis: Decoration.mark({ class: "md-em" }),
  StrongEmphasis: Decoration.mark({ class: "md-strong" }),
  Strikethrough: Decoration.mark({ class: "md-strike" }),
  InlineCode: Decoration.mark({ class: "md-code" }),
  Link: Decoration.mark({ class: "md-link" }),
};
const lineClass: Record<string, string> = {
  Blockquote: "md-quote",
  FencedCode: "md-codeblock",
  CodeBlock: "md-codeblock",
  Table: "md-table",
  SetextHeading1: "md-h md-h1",
  SetextHeading2: "md-h md-h2",
};

function build(view: EditorView): DecorationSet {
  const { state } = view;
  const { doc } = state;
  const out: Range<Decoration>[] = [];
  const seen = new Set<string>();

  const add = (from: number, to: number, deco: Decoration, key: string) => {
    const id = `${key}:${from}:${to}`;
    if (seen.has(id)) return;
    seen.add(id);
    out.push(deco.range(from, to));
  };
  const line = (pos: number, cls: string) => {
    const { from } = doc.lineAt(pos);
    add(from, from, Decoration.line({ class: cls }), cls);
  };
  const hide = (from: number, to: number) => {
    if (from < to) add(from, to, hidden, "hide");
  };
  const touched = (from: number, to: number) =>
    view.hasFocus && state.selection.ranges.some((r) => r.from <= to && r.to >= from);
  const lineTouched = (pos: number) => {
    const l = doc.lineAt(pos);
    return touched(l.from, l.to);
  };
  const withSpace = (to: number) => (doc.sliceString(to, to + 1) === " " ? to + 1 : to);

  for (const visible of view.visibleRanges) {
    syntaxTree(state).iterate({
      from: visible.from,
      to: visible.to,
      enter: (node) => {
        const { name, from, to } = node;
        const parent = node.node.parent;

        if (inlineClass[name]) {
          if (name === "Link") {
            const marks = node.node.getChildren("LinkMark");
            if (!node.node.getChild("URL") || marks.length < 2) return;
            if (!touched(from, to)) {
              hide(marks[0].from, marks[0].to);
              hide(marks[1].from, to);
            }
          }
          add(from, to, inlineClass[name], name);
          return;
        }
        if (lineClass[name]) {
          const last = Math.min(to, visible.to);
          for (let pos = Math.max(from, visible.from); pos <= last; ) {
            const l = doc.lineAt(pos);
            // The underline of a Setext heading is a mark, not part of the title.
            if (name.startsWith("Setext") && l.to >= to) break;
            line(pos, lineClass[name]);
            if (name === "FencedCode") {
              if (l.from <= from) line(pos, "md-codeblock-first");
              if (l.to >= to) line(pos, "md-codeblock-last");
            }
            pos = l.to + 1;
          }
          return;
        }
        if (name.startsWith("ATXHeading")) {
          line(from, `md-h md-h${name.slice(-1)}`);
          return;
        }

        switch (name) {
          case "HeaderMark":
            if (parent?.name.startsWith("ATXHeading") && !lineTouched(from)) {
              // Trailing #s have the space before them instead.
              if (from === parent.from) hide(from, withSpace(to));
              else hide(from, to);
            }
            break;
          case "EmphasisMark":
          case "StrikethroughMark":
          case "CodeMark":
            if (parent && !touched(parent.from, parent.to)) hide(from, to);
            break;
          case "QuoteMark":
            if (!lineTouched(from)) hide(from, withSpace(to));
            break;
          case "HorizontalRule":
            if (!touched(from, to)) {
              line(from, "md-hr");
              hide(from, to);
            }
            break;
          case "ListMark": {
            if (parent?.parent?.name !== "BulletList") {
              add(from, to, Decoration.mark({ class: "md-number" }), "number");
              break;
            }
            if (touched(from, withSpace(to))) break;
            if (parent.getChild("Task")) hide(from, withSpace(to));
            else add(from, to, bullet, "bullet");
            break;
          }
          case "TaskMarker": {
            const checked = /x/i.test(doc.sliceString(from, to));
            const text = withSpace(to);
            const end = doc.lineAt(from).to;
            if (checked && text < end) add(text, end, done, "done");
            if (!touched(from, to)) {
              add(from, to, Decoration.replace({ widget: new Checkbox(checked) }), "task");
            }
            break;
          }
        }
      },
    });
  }
  return Decoration.set(out, true);
}

const treeChanged = (a: EditorState, b: EditorState) => syntaxTree(a) !== syntaxTree(b);

const plugin = ViewPlugin.fromClass(
  class {
    decorations: DecorationSet;
    constructor(view: EditorView) {
      this.decorations = build(view);
    }
    update(u: ViewUpdate) {
      // Changing the DOM around a composition makes the IME drop or duplicate text.
      if (u.view.composing) {
        this.decorations = this.decorations.map(u.changes);
        return;
      }
      if (
        u.docChanged ||
        u.selectionSet ||
        u.viewportChanged ||
        u.focusChanged ||
        treeChanged(u.startState, u.state) ||
        u.transactions.some((t) => t.effects.some((e) => e.is(recompute)))
      ) {
        this.decorations = build(u.view);
      }
    }
  },
  { decorations: (p) => p.decorations },
);

export const livePreview = [
  plugin,
  EditorView.domEventHandlers({
    compositionend: (_e, view) => {
      // CodeMirror still counts as composing for a moment after this event.
      setTimeout(() => {
        if (view.dom.isConnected && !view.composing) view.dispatch({ effects: recompute.of(null) });
      }, 60);
    },
  }),
];
