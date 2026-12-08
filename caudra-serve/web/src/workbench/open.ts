import { toast } from "sonner"

import { chatTabId, worktreeRef, type CenterTab, type CompareSide, type DiffTarget, type TabId, type WorktreeRef } from "@/center/model"
import type { Attachment } from "@/composer/draft"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { counted } from "#web/lib/clipboard"
import type { Worktree } from "@/projects/api"
import { usePanel, useShowPanel } from "#web/router"
import { useApp, type AppState } from "@/store"
import type { CompareOptions, DiffOptions, OpenFileOptions, Placing } from "@/store/center"
import { folderHolding } from "@/workbench/model"
import { workbenchClientIn, worktreeRefOf } from "./use-worktree"

export const OPEN_IN_MERGE_EDITOR = "Open in Merge Editor"
const MIDDLE_BUTTON = 1

export function outsideFolders(path: string): string {
  return `${path} is outside the session's project and Caudra's folders, so the workbench cannot open it.`
}

/** How a gesture opens a tab. */
export type OpenIntent = Omit<Placing, "source">

export type MergePreview = Omit<Extract<CenterTab, { kind: "merge-preview" }>, "kind" | keyof WorktreeRef>

type Gesture = { ctrlKey: boolean; metaKey: boolean; altKey: boolean; button?: number }

/** What a click or key asks for: Ctrl, Cmd or Alt opens to the side, and a
 * middle click keeps the tab and leaves the keyboard where it is. */
export function openIntent(gesture: Gesture, keep: boolean): OpenIntent {
  const middle = gesture.button === MIDDLE_BUTTON
  return { keep: keep || middle, side: gesture.ctrlKey || gesture.metaKey || gesture.altKey, background: middle }
}

/** An `onAuxClick` handler that opens on a middle click. */
export function onMiddleClick(open: (intent: OpenIntent) => void): (event: Gesture) => void {
  return event => { if (event.button === MIDDLE_BUTTON) open(openIntent(event, true)) }
}

/** Opens files, diffs, merges, commits, the commit graph and the board in tabs. A phone
 * shows the tabs, which its panels cover. Opened from tab `source`, they open
 * where `source` stays in sight, except on a phone, which shows one tab and
 * never splits. */
/** Selects a folder in the Files tree and shows the panel, from a component that may render outside the router. */
export function useRevealFolder() {
  const revealInFiles = useApp(state => state.revealInFiles)
  const showPanel = useShowPanel()
  return (worktree: WorktreeRef, path: string) => { revealInFiles(worktree, path); showPanel("files") }
}

export function useOpenInTab(source?: TabId) {
  const phone = usePhoneLayout()
  const { setPanel } = usePanel()
  const openFile = useApp(state => state.openFile)
  const openDiff = useApp(state => state.openDiff)
  const openGraph = useApp(state => state.openGraph)
  const openCommit = useApp(state => state.openCommit)
  const openMerge = useApp(state => state.openMerge)
  const openCompare = useApp(state => state.openCompare)
  const openCenterTab = useApp(state => state.openCenterTab)
  const revealInFiles = useApp(state => state.revealInFiles)
  const where: Placing = phone ? { side: false } : source === undefined ? {} : { source }
  const show = () => { if (phone) setPanel("chat") }
  return {
    file: (worktree: WorktreeRef, path: string, options?: OpenFileOptions) => { openFile(worktree, path, { ...options, ...where }); show() },
    /** Opens the file and selects it in the Files tree, which a desktop shows at once. */
    reveal: (worktree: WorktreeRef, path: string, intent?: OpenIntent) => { openFile(worktree, path, { ...intent, ...where }); revealInFiles(worktree, path); setPanel(phone ? "chat" : "files") },
    /** Selects a folder in the Files tree without opening anything. */
    revealFolder: (worktree: WorktreeRef, path: string) => { revealInFiles(worktree, path); setPanel("files") },
    diff: (worktree: WorktreeRef, path: string, target: DiffTarget, options?: DiffOptions) => { openDiff(worktree, path, target, { ...options, ...where }); show() },
    graph: (worktree: WorktreeRef, commit?: string) => { openGraph(worktree, commit); show() },
    board: (worktree: WorktreeRef) => { openCenterTab({ kind: "board", ...worktreeRef(worktree) }, { focus: true }); show() },
    commit: (worktree: WorktreeRef, id: string, intent?: OpenIntent) => { openCommit(worktree, id, { ...intent, ...where }); show() },
    merge: (worktree: WorktreeRef, path: string, conflict?: number) => { openMerge(worktree, path, conflict); show() },
    /** Opens what `head` changed against `base`: two folders or whole revisions in a compare tab. */
    compare: (worktree: WorktreeRef, base: CompareSide, head: CompareSide, options?: CompareOptions) => { openCompare(worktree, base, head, { ...options, ...where }); show() },
    /** Shows one file as merging commit `head` into commit `base` would leave it. */
    mergePreview: (worktree: WorktreeRef, preview: MergePreview) => { openCenterTab({ kind: "merge-preview", ...worktreeRef(worktree), ...preview }, { focus: true }); show() },
  }
}

/** Opens absolute `path` from the Caudra folder of `tree` that holds it, such as the project's
 * scratch directory, where `apps.checkout` puts its drafts. */
export async function openInCaudraFolder(state: AppState, tree: Worktree, path: string, options: OpenFileOptions) {
  const { mounts } = await workbenchClientIn(state, tree).caudraMounts()
  const parent = worktreeRefOf(tree)
  state.setCaudraMounts(parent, mounts)
  const held = folderHolding(path, mounts)
  if (held === null) throw new Error(outsideFolders(path))
  state.openFile(worktreeRef({ ...parent, worktree: held.folder.id }), held.path, options)
}

/** Adds `attachment` to the open session's draft, with a toast that shows the chat and the notes
 * the model reads beside its images. Open chat takes the focus out of the toast first: the toaster
 * hands it back to where it was before once it leaves, which would otherwise be on the reader's next
 * click, into the prompt. */
export function useAddToChat() {
  const phone = usePhoneLayout()
  const { sessionId, setPanel } = usePanel()
  const addAttachments = useApp(state => state.addAttachments)
  const focusTab = useApp(state => state.focusCenterTab)
  return (...attachments: Attachment[]) => {
    if (!sessionId || !addAttachments(sessionId, attachments)) return false
    const added = attachments.length === 1 ? attachments[0]!.name : counted(attachments.length, "file", "files")
    const notes = attachments.flatMap(attachment => (attachment.kind === "image" && attachment.note ? [attachment.note] : []))
    toast.success(`Added ${added} to the chat`, { description: notes.join(" ") || undefined, action: { label: "Open chat", onClick: event => { event.currentTarget.blur(); focusTab(chatTabId(sessionId)); if (phone) setPanel("chat") } } })
    return true
  }
}
