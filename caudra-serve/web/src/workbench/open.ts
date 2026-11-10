import type { DiffTarget, WorktreeRef } from "@/center/model"
import { usePhoneLayout } from "@/hooks/use-mobile"
import { usePanel } from "@/router"
import { useApp } from "@/store"
import type { DiffOptions, OpenFileOptions } from "@/store/center"

/** Opens files, diffs, commits and the commit graph in tabs. A phone shows the tabs, which its panels cover. */
export function useOpenInTab() {
  const phone = usePhoneLayout()
  const { setPanel } = usePanel()
  const openFile = useApp(state => state.openFile)
  const openDiff = useApp(state => state.openDiff)
  const openGraph = useApp(state => state.openGraph)
  const openCommit = useApp(state => state.openCommit)
  const revealInFiles = useApp(state => state.revealInFiles)
  const show = () => { if (phone) setPanel("chat") }
  return {
    file: (worktree: WorktreeRef, path: string, options?: OpenFileOptions) => { openFile(worktree, path, options); show() },
    /** Opens the file and selects it in the Files tree, which a desktop shows at once. */
    reveal: (worktree: WorktreeRef, path: string) => { openFile(worktree, path); revealInFiles(worktree, path); setPanel(phone ? "chat" : "files") },
    diff: (worktree: WorktreeRef, path: string, target: DiffTarget, options?: DiffOptions) => { openDiff(worktree, path, target, options); show() },
    graph: (worktree: WorktreeRef, commit?: string) => { openGraph(worktree, commit); show() },
    commit: (worktree: WorktreeRef, id: string) => { openCommit(worktree, id); show() },
  }
}
