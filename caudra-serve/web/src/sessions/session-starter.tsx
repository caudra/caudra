import { lazy, Suspense, useContext, useEffect, useRef, useState, type Ref } from "react"
import { FolderIcon } from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import type { ChatPlacement } from "@/center/model"
import { NEW_SESSION } from "#web/components/shell"
import { Button } from "#web/components/ui/button"
import { Textarea } from "#web/components/ui/textarea"
import { HubLoginDialog } from "#web/hub-provider-accounts/login-dialog"
import { MachineMark } from "#web/nodes/machine-mark"
import { SELF_NODE } from "@/lib/node"
import { placeLabel } from "@/projects/api"
import { defaultPlace, type SessionPlace } from "@/sessions/place"
import { placeRefusal, START_FAILED, startSession } from "@/sessions/start"
import { everyProject, machineLabel, StoreContext, useApp } from "@/store"

const PlacePicker = lazy(() => import("#web/sessions/place-picker"))

export const CHOOSE_PLACE = "Choose a place"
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
  promptRef,
  complete,
  onBusyChange,
}: {
  place?: Partial<SessionPlace>
  placement?: ChatPlacement
  initialText?: string
  sends?: boolean
  autoFocus?: boolean
  promptRef?: Ref<HTMLTextAreaElement>
  complete?: (session: string) => void
  onBusyChange?: (busy: boolean) => void
}) {
  const store = useContext(StoreContext)!
  const offered = useApp(useShallow((state) => defaultPlace(state, place)))
  const [chosen, setChosen] = useState<SessionPlace | null>(null)
  const target = chosen ?? offered
  const placeChip = useRef<HTMLButtonElement>(null)
  const refreshSetup = useApp(state => state.refreshSetup)
  const model = useApp(state => state.modelSetup)
  const missing = (target?.node ?? SELF_NODE) === SELF_NODE && model?.ready === false
  useEffect(() => {
    void refreshSetup()
    window.addEventListener("focus", refreshSetup)
    return () => window.removeEventListener("focus", refreshSetup)
  }, [refreshSetup])
  const listed = useApp((state) => state.projectTree !== null || state.projectsError !== null)
  const [choosing, setChoosing] = useState<boolean | null>(null)
  // The picker opens itself only once the places are listed and none is offered, and then stays
  // open until the person picks or closes it, so a place that arrives later never closes it under them.
  if (choosing === null && listed && target === null) setChoosing(true)
  const picking = choosing === true
  const where = useApp((state) => (target === null ? CHOOSE_PLACE : placeLabel(target.cwd, everyProject(state))))
  const machine = useApp((state) => (target === null ? null : machineLabel(state, target.node)))
  const refusal = useApp((state) => (target === null ? null : placeRefusal(state, target.node)))
  const [text, setText] = useState(initialText)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const working = (value: boolean) => {
    setBusy(value)
    onBusyChange?.(value)
  }
  const submit = async () => {
    if (busy || target === null || refusal !== null || missing) return
    working(true)
    setError(null)
    try {
      const session = await startSession(store, target, { placement, text, sends })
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
          aria-busy={target === null && !listed}
          data-testid="place-chip"
          ref={placeChip}
          title={target?.cwd}
          disabled={busy}
          onClick={() => setChoosing(!picking)}
        >
          <FolderIcon aria-hidden />
          <span className="truncate">{where}</span>
          {target !== null && machine !== null && (
            <span className="flex min-w-0 items-center gap-1 text-muted-foreground">
              <MachineMark node={target.node} />
              <span className="truncate">{machine}</span>
            </span>
          )}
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
                placeChip.current?.focus()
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
          ref={promptRef}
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
        {missing && (
          <div className="flex flex-wrap items-center gap-x-2 text-sm text-muted-foreground" data-testid="provider-notice">
            {model.provider ? `Sign in to ${model.provider} to start a session.` : "Connect a model provider to start a session."}
            <HubLoginDialog trigger={<Button type="button" size="sm" variant="link" className="px-0 pointer-coarse:min-h-11">Connect</Button>} />
          </div>
        )}
        <Button type="submit" className="justify-self-start" disabled={busy || target === null || refusal !== null || missing} data-testid="new-session">
          {busy ? "Starting…" : NEW_SESSION}
        </Button>
      </form>
    </div>
  )
}
