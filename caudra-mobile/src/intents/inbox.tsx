import { useContext, useEffect, useState } from "react"
import Constants from "expo-constants"
import { router } from "expo-router"

import { PDF_FEATURE } from "@/acp/composer"
import { draftRefusal, joinedDrafts } from "@/composer/draft"
import { featureNotice } from "@/connection/compatibility"
import { errorMessage } from "@/lib/error-message"
import { nodeOf } from "@/lib/node"
import { PROMPT_LINK_SCHEME } from "@/navigation/prompt-link"
import type { ListedSession } from "@/sessions/api"
import { sessionFeatures, StoreContext, useApp, type AppStore } from "@/store"
import { fileAttachment } from "~/composer/pick-attachment"
import { handOff } from "~/intents/handoff"
import { tookLaunchShare } from "~/intents/launch-share"
import { SendToSheet, type ShareTarget } from "~/intents/send-to"
import { createShareQueue, type ShareQueue } from "~/intents/share-queue"
import { SHARE_LIMITS, sharedDraft } from "~/intents/shared-draft"
import { appShortcuts, recentSessions } from "~/intents/shortcuts"
import { chatHref, newSessionHref } from "~/navigation/routes"
import type { ServerConnection } from "~/servers/connection"
import { nativeNotifier } from "~/servers/notifier"
import { useServers } from "~/servers/provider"
import { intents, type SharedContent } from "../../modules/intents"

/** How many of the latest sessions the Send to sheet offers. */
const SHARE_SESSIONS = 5
const PDF_LABEL = "PDF attachments"
const NO_SESSIONS: ListedSession[] = []

function appScheme(): string {
  const scheme = Constants.expoConfig?.scheme
  return (Array.isArray(scheme) ? scheme[0] : scheme) ?? PROMPT_LINK_SCHEME
}

/** Keeps the launcher's shortcuts to the latest sessions of the server shown. */
function useAppShortcuts(server: ServerConnection | null) {
  useEffect(() => {
    if (!intents) return
    const scheme = appScheme()
    let shown = ""
    const update = (listed: ListedSession[] | null) => {
      const shortcuts = appShortcuts(server === null ? null : { id: server.id, listed }, scheme)
      const key = JSON.stringify(shortcuts)
      if (key === shown) return
      shown = key
      try {
        intents?.setShortcuts(shortcuts)
      } catch (error) {
        console.warn("Caudra could not update its shortcuts", error)
      }
    }
    update(server?.store.getState().listed ?? null)
    return server?.store.subscribe((state, previous) => {
      if (state.listed !== previous.listed) update(state.listed)
    })
  }, [server])
}

/** Fills the composer `target` names with `shared`, then opens it. */
async function deliver(store: AppStore, shared: SharedContent, target: ShareTarget) {
  const state = store.getState()
  const features = target.kind === "session" ? sessionFeatures(state, target.session.id) : state.serverFeatures
  const pdfNotice = featureNotice(features, PDF_FEATURE, PDF_LABEL)
  const { draft, problems } = await sharedDraft(shared, (file) => fileAttachment(file, pdfNotice))
  const refusal = target.kind === "new" ? draftRefusal(draft) : store.getState().updateOutsideDraft(target.session.id, (current) => joinedDrafts(current, draft))
  if (target.kind === "new") {
    router.navigate(newSessionHref(handOff(draft)))
  } else {
    router.navigate(chatHref(nodeOf(target.session), target.session.id))
  }
  return refusal === null ? problems : [...problems, refusal]
}

function ShareSheet({ store, shared, queue }: { store: AppStore; shared: SharedContent | null; queue: ShareQueue }) {
  const listed = useApp((state) => state.listed) ?? NO_SESSIONS
  const [busy, setBusy] = useState(false)

  async function pick(target: ShareTarget) {
    if (shared === null) return
    setBusy(true)
    queue.reading(shared)
    try {
      const problems = await deliver(store, shared, target)
      if (problems.length > 0) nativeNotifier.error(problems.join("\n"))
    } catch (error) {
      nativeNotifier.error(errorMessage(error))
    } finally {
      setBusy(false)
      queue.finish(shared)
    }
  }

  return <SendToSheet shared={shared} sessions={recentSessions(listed, SHARE_SESSIONS)} busy={busy} pick={(target) => void pick(target)} dismiss={() => { if (shared !== null) queue.finish(shared) }} />
}

/** Takes what other apps share and asks where it goes, and keeps the launcher's shortcuts current. */
export function IntentsInbox() {
  const store = useContext(StoreContext)
  const [shared, setShared] = useState<SharedContent | null>(null)
  const [queue] = useState(() => intents && createShareQueue(intents, SHARE_LIMITS, setShared))
  useAppShortcuts(useServers().active)

  useEffect(() => {
    if (!intents || !queue) {
      tookLaunchShare(false)
      return
    }
    void queue.take().then(tookLaunchShare)
    const subscription = intents.addListener("shared", () => void queue.take())
    return () => subscription.remove()
  }, [queue])

  if (store === null || queue === null) return null
  return <ShareSheet store={store} shared={shared} queue={queue} />
}
