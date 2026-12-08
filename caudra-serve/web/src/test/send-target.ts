import { SELF_NODE } from "@/lib/node"
import type { WorktreeFile } from "@/sessions/source"
import type { AppStore } from "@/store"

export const TARGET_ROOT = "/work/app"
export const TARGET_TITLE = "Fix the login form"
/** The label of the button that adds to the session {@link listTarget} lists. */
export const ADD_TO_TARGET = `Add to ${TARGET_TITLE}`

/** Lists session `id` as working in {@link TARGET_ROOT}, so a source there adds to it in one click. */
export function listTarget(store: AppStore, id: string) {
  store.setState({ projectTree: [{ id: "app", root: TARGET_ROOT, name: "app", worktrees: null, sessions: [{ id, title: TARGET_TITLE, cwd: TARGET_ROOT, updated_at: 1 }] }] })
}

export function targetFile(path: string): WorktreeFile {
  return { kind: "file", node: SELF_NODE, root: TARGET_ROOT, path }
}
