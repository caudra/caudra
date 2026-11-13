import { useEffect } from "react"

import { activeTab, FIRST_CHAT } from "@/center/model"
import { useTabFace } from "@/center/tab-group"
import { brief } from "@/chat/budget"
import { PANELS } from "@/components/workspace"
import { usePhoneLayout } from "@/hooks/use-mobile"
import { documentTitle, type TitlePart } from "@/lib/document-title"
import { baseName } from "@/lib/paths"
import { usePanel } from "@/router"
import { useApp } from "@/store"
import { useWorktree } from "@/workbench/use-worktree"

export const SIGN_IN_TITLE = "Sign in"
export const UNSAVED_MARK = "● "

/** What the page shows: the sign-in, the phone's panel, else the focused tab. */
function useShownParts(): TitlePart[] {
  const phone = usePhoneLayout()
  const { panel } = usePanel()
  const signedOut = useApp((state) => state.connection === "signed-out")
  const tab = useApp((state) => state.center.tabs[activeTab(state.center)] ?? FIRST_CHAT)
  const face = useTabFace(tab)
  const worktree = useWorktree()
  if (signedOut) return [SIGN_IN_TITLE]
  if (phone && panel !== "chat") return [PANELS[panel].label, worktree && baseName(worktree.root)]
  return [`${face.unsaved ? UNSAVED_MARK : ""}${brief(face.heading ?? face.label)}`, ...(face.place ?? [])]
}

/** Names what the page shows in the browser tab's title. */
export function useDocumentTitle(needing: number) {
  const title = documentTitle(needing, useShownParts())
  useEffect(() => {
    document.title = title
  }, [title])
}
