import type { DiffTarget, WorktreeRef } from "@/center/model"
import { usePhoneLayout } from "@/hooks/use-mobile"
import { usePanel } from "@/router"
import { useApp } from "@/store"
import type { OpenFileOptions } from "@/store/center"

/** Opens files and diffs in tabs. A phone shows the tabs, which its panels cover. */
export function useOpenInTab() {
  const phone = usePhoneLayout()
  const { setPanel } = usePanel()
  const openFile = useApp(state => state.openFile)
  const openDiff = useApp(state => state.openDiff)
  const show = () => { if (phone) setPanel("chat") }
  return {
    file: (worktree: WorktreeRef, path: string, options?: OpenFileOptions) => { openFile(worktree, path, options); show() },
    diff: (worktree: WorktreeRef, path: string, target: DiffTarget, options?: Pick<OpenFileOptions, "pin">) => { openDiff(worktree, path, target, options); show() },
  }
}
