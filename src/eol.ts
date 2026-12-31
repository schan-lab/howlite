/**
 * CodeMirror normalises line breaks, so remember what the file used.
 * "mixed" files keep their stray \r characters inside the document.
 */
export type Eol = "lf" | "crlf" | "mixed";

export function detectEol(text: string): Eol {
  if (!text.includes("\r")) return "lf";
  return /(^|[^\r])\n|\r(?!\n)/.test(text) ? "mixed" : "crlf";
}

/** `text` is the editor document joined with \n. */
export function toDisk(text: string, eol: Eol): string {
  return eol === "crlf" ? text.replaceAll("\n", "\r\n") : text;
}
