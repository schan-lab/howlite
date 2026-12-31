import { defaultKeymap, history, historyKeymap, indentWithTab } from "@codemirror/commands";
import { HighlightStyle, syntaxHighlighting } from "@codemirror/language";
import { markdown, markdownLanguage } from "@codemirror/lang-markdown";
import { EditorState } from "@codemirror/state";
import { EditorView, keymap, placeholder } from "@codemirror/view";
import { tags } from "@lezer/highlight";
import type { Eol } from "./eol.ts";
import { livePreview } from "./livePreview.ts";
import type { Surface } from "./session.ts";

const highlight = HighlightStyle.define([
  { tag: [tags.processingInstruction, tags.url, tags.labelName, tags.contentSeparator], class: "md-mark" },
]);

export class Editor implements Surface {
  readonly view: EditorView;
  private onChange: () => void;

  constructor(parent: HTMLElement, onChange: () => void) {
    this.onChange = onChange;
    this.view = new EditorView({ parent, state: this.state("", "lf", 0) });
  }

  private state(text: string, eol: Eol, cursor: number): EditorState {
    // A fixed separator keeps stray \r characters of mixed files in the document.
    const separator = eol === "mixed" ? [EditorState.lineSeparator.of("\n")] : [];
    const state = EditorState.create({
      doc: text,
      extensions: [
        separator,
        history(),
        keymap.of([...defaultKeymap, ...historyKeymap, indentWithTab]),
        markdown({ base: markdownLanguage }),
        syntaxHighlighting(highlight),
        livePreview,
        placeholder("書きはじめる…"),
        EditorView.lineWrapping,
        EditorView.contentAttributes.of({ "aria-label": "ノート本文", spellcheck: "false" }),
        EditorView.updateListener.of((u) => {
          if (u.docChanged) this.onChange();
        }),
      ],
    });
    const anchor = Math.min(cursor, state.doc.length);
    return state.update({ selection: { anchor } }).state;
  }

  getText(): string {
    return this.view.state.doc.toString();
  }

  setText(text: string, eol: Eol, keepCursor: boolean): void {
    const cursor = keepCursor ? this.view.state.selection.main.head : 0;
    const top = keepCursor ? this.view.scrollDOM.scrollTop : 0;
    this.view.setState(this.state(text, eol, cursor));
    this.view.requestMeasure({
      read: () => null,
      write: () => {
        this.view.scrollDOM.scrollTop = top;
      },
    });
  }

  clear(): void {
    this.setText("", "lf", false);
  }

  isComposing(): boolean {
    return this.view.composing || this.view.compositionStarted;
  }

  focus(): void {
    this.view.focus();
  }
}
