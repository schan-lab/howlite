/** Errors from Rust arrive as { kind, message?, ... }. */
export interface AppError {
  kind: string;
  message?: string;
  onDisk?: number;
  onGithub?: number;
}

const MESSAGES: Record<string, (detail: string) => string> = {
  noVault: () => "フォルダが開かれていません。",
  invalidPath: (p) => `この名前は使えません: ${p}`,
  notFound: (p) => `ノートが見つかりません: ${p}`,
  alreadyExists: (p) => `同じ名前のノートがあります: ${p}`,
  notUtf8: (p) => `UTF-8ではないため開けません: ${p}`,
  io: (m) => `ファイルを読み書きできません: ${m}`,
  offline: () => "GitHubに接続できません。",
  auth: () => "GitHubにログインし直してください。",
  remote: (m) => `GitHubとの同期に失敗しました: ${m}`,
  local: (m) => `同期中に問題が起きました: ${m}`,
  gitCheckout: () =>
    "このフォルダはgitリポジトリなので同期できません。gitと同期が互いの変更を取り消すおそれがあります。別のフォルダを開いてください。",
};

export function asAppError(e: unknown): AppError {
  if (typeof e === "object" && e !== null && "kind" in e) return e as AppError;
  return { kind: "", message: e instanceof Error ? e.message : String(e) };
}

export function describe(e: unknown): string {
  const { kind, message = "" } = asAppError(e);
  return MESSAGES[kind]?.(message) ?? message;
}
