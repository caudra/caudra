import { useEffect } from "react"
import { useRouterState } from "@tanstack/react-router"

import { activeTab, HOME } from "@/center/model"
import { useTabFace } from "#web/center/tab-group"
import { brief } from "@/chat/budget"
import { PANELS } from "#web/components/workspace"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { documentTitle, type TitlePart } from "#web/lib/document-title"
import { baseName } from "@/lib/paths"
import { FLEET_PAGES } from "#web/fleet/layout"
import { SELF_NODE } from "@/lib/node"
import { NODE_SECTION_LABELS } from "@/nodes/fleet"
import { useFleetShown, useNodeParam, useNodeSection, usePanel } from "#web/router"
import { hubName, listedNodes, useApp } from "@/store"
import { useWorktree } from "#web/workbench/use-worktree"

export const SIGN_IN_TITLE = "Sign in"
export const UNSAVED_MARK = "● "

/** A fleet page's name, with the machine a node page shows; null while no fleet page shows. */
function useFleetParts(): TitlePart[] | null {
  const fleet = useFleetShown()
  const pathname = useRouterState({ select: (state) => state.location.pathname })
  const node = useNodeParam()
  const section = useNodeSection()
  const machine = useApp((state) => node === SELF_NODE ? hubName(state) : listedNodes(state).find((listed) => listed.id === node)?.label)
  if (!fleet) return null
  if (node !== undefined) return [NODE_SECTION_LABELS[section], machine]
  return [FLEET_PAGES.find((page) => page.to === pathname)?.label]
}

/** What the page shows: the sign-in, a fleet page, the phone's panel, else the focused tab. */
function useShownParts(): TitlePart[] {
  const fleet = useFleetParts()
  const phone = usePhoneLayout()
  const { panel } = usePanel()
  const signedOut = useApp((state) => state.connection === "signed-out")
  const tab = useApp((state) => state.center.tabs[activeTab(state.center)] ?? HOME)
  const face = useTabFace(tab)
  const worktree = useWorktree()
  if (signedOut) return [SIGN_IN_TITLE]
  if (fleet) return fleet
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
