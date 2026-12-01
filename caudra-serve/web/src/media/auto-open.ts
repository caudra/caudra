import { useContext, useEffect, useEffectEvent, useRef } from "react"

import { useOnFleetPage, usePanel } from "#web/router"
import { lastTurn } from "@/chat/turns"
import type { ChatSession } from "@/chat/types"
import { ARTIFACTS_PANEL, CLEARED_ARTIFACT_CHOICE, artifactId, autoOpens, watchArtifacts, type ArtifactWatch } from "@/media/artifacts"
import type { MediaItem } from "@/media/model"
import { StoreContext } from "@/store"
import { useArtifactsAutoOpen } from "./auto-open-setting"

/** Marks the panel whose focus keeps a new artifact from replacing what it shows. */
export const ARTIFACTS_PANEL_ATTRIBUTE = "data-artifacts-panel"
const BUSY = `[${ARTIFACTS_PANEL_ATTRIBUTE}] :focus, [${ARTIFACTS_PANEL_ATTRIBUTE}]:focus-within, [role="dialog"], [role="alertdialog"]`

/** Opens the Artifacts panel on an artifact the session's running work makes, as
 * {@link autoOpens} allows. It lives beside the panel rather than in the chat machine: the
 * panel, the setting, and focus are this page's alone, and the app shows no panel. */
export function useArtifactAutoOpen(phone: boolean) {
  const store = useContext(StoreContext)
  const { panel, search, sessionId, setPanel } = usePanel()
  const [enabled] = useArtifactsAutoOpen()
  const away = useOnFleetPage()
  const watch = useRef<ArtifactWatch | null>(null)
  const dismissed = useRef<string | null>(null)
  const shown = useRef(panel)

  useEffect(() => {
    if (shown.current === ARTIFACTS_PANEL && panel !== ARTIFACTS_PANEL) dismissed.current = watch.current?.turn ?? null
    shown.current = panel
  }, [panel])

  const open = useEffectEvent((fresh: MediaItem[], turn: string | null) => {
    const id = artifactId(fresh.at(-1)!)
    const busy = away || search.media !== undefined || document.querySelector(BUSY) !== null
    if (id && autoOpens({ enabled, phone, panel, busy, dismissed: turn !== null && dismissed.current === turn }))
      setPanel(ARTIFACTS_PANEL, { ...CLEARED_ARTIFACT_CHOICE, artifact: id })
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
      if (next.fresh.length > 0) open(next.fresh, next.watch.turn)
    }
    check()
    return store.subscribe(check)
  }, [store, sessionId])
}
