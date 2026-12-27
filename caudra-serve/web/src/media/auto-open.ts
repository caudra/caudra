import { useContext, useEffect, useEffectEvent, useRef, useState } from "react"

import { readLayout, saveLayout } from "#web/lib/layout"
import { useOnFleetPage, usePanel } from "#web/router"
import { lastTurn } from "@/chat/turns"
import type { ChatSession } from "@/chat/types"
import { ARTIFACTS_PANEL, autoOpens, watchArtifacts, type ArtifactChoice, type ArtifactWatch } from "@/media/artifacts"
import { StoreContext } from "@/store"
import { useArtifactsAutoOpen } from "./auto-open-setting"

const OPEN_DIALOG = '[role="dialog"], [role="alertdialog"]'
const NOTHING_NEW: readonly string[] = []

/** Opens the Artifacts panel on a result the session's running work finishes, as
 * {@link autoOpens} allows. It lives beside the panel rather than in the chat machine: the
 * panel, the setting, and what the reader closed are this page's alone. Returns the ids of the
 * artifacts made or changed since the session was opened and not shown in the panel yet; closing or
 * leaving the panel clears them. */
export function useArtifactAutoOpen(phone: boolean): readonly string[] {
  const store = useContext(StoreContext)
  const { panel, search, sessionId, setPanel } = usePanel()
  const [enabled] = useArtifactsAutoOpen()
  const away = useOnFleetPage()
  const watch = useRef<ArtifactWatch | null>(null)
  const shown = useRef({ panel, sessionId })
  const [unseen, setUnseen] = useState({ sessionId, ids: NOTHING_NEW })
  const viewed = panel === ARTIFACTS_PANEL ? search.artifact : undefined

  useEffect(() => {
    if (viewed !== undefined) setUnseen((kept) => (kept.ids.includes(viewed) ? { ...kept, ids: kept.ids.filter((id) => id !== viewed) } : kept))
  }, [viewed])

  useEffect(() => {
    const before = shown.current
    shown.current = { panel, sessionId }
    if (panel === ARTIFACTS_PANEL) return saveLayout(localStorage, sessionId, { artifactsClosed: undefined })
    if (before.panel !== ARTIFACTS_PANEL || before.sessionId !== sessionId) return
    setUnseen({ sessionId, ids: NOTHING_NEW })
    if (panel === "chat") saveLayout(localStorage, sessionId, { artifactsClosed: true })
  }, [panel, sessionId])

  const opens = () => {
    const busy = away || document.querySelector(OPEN_DIALOG) !== null
    const dismissed = readLayout(localStorage, sessionId).artifactsClosed === true
    return autoOpens({ enabled, phone, panel, busy, dismissed })
  }

  const changed = useEffectEvent((fresh: readonly string[], choice?: ArtifactChoice) => {
    const opened = choice && opens() ? choice : null
    const seen = opened ? opened.artifact : viewed
    const added = fresh.filter((id) => id !== seen)
    if (added.length > 0) setUnseen((kept) => ({ sessionId, ids: [...new Set([...(kept.sessionId === sessionId ? kept.ids : NOTHING_NEW), ...added])] }))
    if (opened) setPanel(ARTIFACTS_PANEL, opened)
  })

  useEffect(() => {
    if (!store || !sessionId) return
    watch.current = null
    let read: ChatSession | undefined
    const check = () => {
      const session = store.getState().sessions[sessionId]
      if (!session || (read && read.turns === session.turns && read.entities === session.entities && read.readiness === session.readiness)) return
      read = session
      const next = watchArtifacts(watch.current, sessionId, session.readiness === "ready", lastTurn(session.turns), session.entities)
      watch.current = next.watch
      if (next.fresh.length > 0) changed(next.fresh, next.choice)
    }
    check()
    return store.subscribe(check)
  }, [store, sessionId])

  return unseen.sessionId === sessionId ? unseen.ids : NOTHING_NEW
}
