import { toast } from "sonner"

import { chatTabId, type DiffTarget, type WorktreeRef } from "@/center/model"
import type { Attachment } from "@/composer/draft"
import { usePhoneLayout } from "@/hooks/use-mobile"
import { usePanel } from "@/router"
import { useApp } from "@/store"
import type { DiffOptions, OpenFileOptions } from "@/store/center"

export const OPEN_IN_MERGE_EDITOR = "Open in Merge Editor"

/** Opens files, diffs, merges, commits and the commit graph in tabs. A phone shows the tabs, which its panels cover. */
export function useOpenInTab() {
  const phone = usePhoneLayout()
  const { setPanel } = usePanel()
  const openFile = useApp(state => state.openFile)
  const openDiff = useApp(state => state.openDiff)
  const openGraph = useApp(state => state.openGraph)
  const openCommit = useApp(state => state.openCommit)
  const openMerge = useApp(state => state.openMerge)
  const revealInFiles = useApp(state => state.revealInFiles)
  const show = () => { if (phone) setPanel("chat") }
  return {
    file: (worktree: WorktreeRef, path: string, options?: OpenFileOptions) => { openFile(worktree, path, options); show() },
    /** Opens the file and selects it in the Files tree, which a desktop shows at once. */
    reveal: (worktree: WorktreeRef, path: string) => { openFile(worktree, path); revealInFiles(worktree, path); setPanel(phone ? "chat" : "files") },
    diff: (worktree: WorktreeRef, path: string, target: DiffTarget, options?: DiffOptions) => { openDiff(worktree, path, target, options); show() },
    graph: (worktree: WorktreeRef, commit?: string) => { openGraph(worktree, commit); show() },
    commit: (worktree: WorktreeRef, id: string) => { openCommit(worktree, id); show() },
    merge: (worktree: WorktreeRef, path: string, conflict?: number) => { openMerge(worktree, path, conflict); show() },
  }
}

/** Adds `attachment` to the open session's draft, with a toast that shows the chat. */
export function useAddToChat() {
  const phone = usePhoneLayout()
  const { sessionId, setPanel } = usePanel()
  const addAttachments = useApp(state => state.addAttachments)
  const focusTab = useApp(state => state.focusCenterTab)
  return (attachment: Attachment) => {
    if (!sessionId || !addAttachments(sessionId, [attachment])) return false
    toast.success(`Added ${attachment.name} to the chat`, { action: { label: "Open chat", onClick: () => { focusTab(chatTabId(sessionId)); if (phone) setPanel("chat") } } })
    return true
  }
}
