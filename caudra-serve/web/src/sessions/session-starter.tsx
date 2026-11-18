import { lazy, Suspense, useContext, useState } from "react"
import { FolderIcon } from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import type { ChatPlacement } from "@/center/model"
import { NEW_SESSION } from "@/components/shell"
import { Button } from "@/components/ui/button"
import { Textarea } from "@/components/ui/textarea"
import { SELF_NODE } from "@/lib/node"
import { placeLabel } from "@/projects/api"
import { defaultPlace, type SessionPlace } from "@/sessions/place"
import { everyProject, newSessionRefusal, nodeLabel, remoteMachines, StoreContext, useApp } from "@/store"

const PlacePicker = lazy(() => import("@/sessions/place-picker"))

export const CHOOSE_PLACE = "Choose a place"
export const START_FAILED = "Could not start the session"
const PROMPT_HINT = "What should it do? Leave empty to open the chat first."

/** Starts a session in a place it offers, `place` first when given, and sends
 * what the user wrote as its first prompt, or leaves it in the chat's
 * composer unless `sends`. The chat shows as `placement` says. */
export default function SessionStarter({
  place,
  placement = "tab",
  initialText = "",
  sends = true,
  autoFocus = false,
  complete,
  onBusyChange,
}: {
  place?: Partial<SessionPlace>
  placement?: ChatPlacement
  initialText?: string
  sends?: boolean
  autoFocus?: boolean
  complete?: (session: string) => void
  onBusyChange?: (busy: boolean) => void
}) {
  const store = useContext(StoreContext)!
  const offered = useApp(useShallow((state) => defaultPlace(state, place)))
  const [chosen, setChosen] = useState<SessionPlace | null>(null)
  const target = chosen ?? offered
  const [choosing, setChoosing] = useState<boolean | null>(null)
  const picking = choosing ?? target === null
  const label = useApp((state) => {
    if (target === null) return CHOOSE_PLACE
    const where = placeLabel(target.cwd, everyProject(state))
    return target.node === SELF_NODE ? where : `${where} · ${nodeLabel(state, target.node)}`
  })
  const refusal = useApp((state) => {
    const machine = target === null ? undefined : remoteMachines(state).find((remote) => remote.id === target.node)
    return machine === undefined ? null : newSessionRefusal(machine, target?.instance)
  })
  const [text, setText] = useState(initialText)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const working = (value: boolean) => {
    setBusy(value)
    onBusyChange?.(value)
  }
  const submit = async () => {
    if (busy || target === null || refusal !== null) return
    working(true)
    setError(null)
    try {
      const previous = store.getState().activeSessionId
      await store.getState().newSession(target.cwd, undefined, target.node, target.instance, placement)
      const state = store.getState()
      const session = state.activeSessionId
      if (state.chatError || session === null || session === previous) throw new Error(state.chatError ?? START_FAILED)
      const draft = { text: text.trim(), attachments: [] }
      if (draft.text !== "" && !(sends && state.submitDraft(session, draft, "queue"))) state.setDraft(session, draft)
      setText("")
      complete?.(session)
    } catch (error) {
      setError(error instanceof Error ? error.message : START_FAILED)
    } finally {
      working(false)
    }
  }
  return (
    <div data-testid="new-session-flow" className="grid min-w-0 gap-3">
      <div className="flex min-w-0 flex-wrap items-center gap-2 text-sm">
        <span className="text-muted-foreground">Start in</span>
        <Button
          type="button"
          variant="outline"
          size="sm"
          className="min-w-0 max-w-full"
          aria-expanded={picking}
          data-testid="place-chip"
          title={target?.cwd}
          disabled={busy}
          onClick={() => setChoosing(!picking)}
        >
          <FolderIcon aria-hidden />
          <span className="truncate">{label}</span>
        </Button>
      </div>
      {picking && (
        <div className="rounded-md border p-3">
          <Suspense fallback={<p role="status">Loading places…</p>}>
            <PlacePicker
              place={target ?? place}
              onBusyChange={working}
              pick={(picked) => {
                setChosen(picked)
                setChoosing(false)
              }}
            />
          </Suspense>
        </div>
      )}
      <form
        className="grid min-w-0 gap-3"
        onSubmit={(event) => {
          event.preventDefault()
          void submit()
        }}
      >
        <Textarea
          aria-label="First prompt"
          data-testid="starter-prompt"
          className="max-h-60"
          placeholder={PROMPT_HINT}
          value={text}
          disabled={busy}
          autoFocus={autoFocus}
          onChange={(event) => setText(event.target.value)}
          onKeyDown={(event) => {
            if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing) return
            event.preventDefault()
            void submit()
          }}
        />
        {refusal !== null && (
          <p role="alert" className="text-sm text-destructive" data-testid="machine-refusal">
            {refusal}
          </p>
        )}
        {error && (
          <p role="alert" className="text-sm text-destructive">
            {error}
          </p>
        )}
        <Button type="submit" className="justify-self-start" disabled={busy || target === null || refusal !== null} data-testid="new-session">
          {busy ? "Starting…" : NEW_SESSION}
        </Button>
      </form>
    </div>
  )
}
