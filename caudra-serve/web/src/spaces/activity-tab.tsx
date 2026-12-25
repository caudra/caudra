import { useEffect, useId, useState } from "react"
import { ChevronDownIcon, Undo2Icon } from "lucide-react"
import { toast } from "sonner"

import { Button } from "#web/components/ui/button"
import { useNow } from "#web/hooks/use-now"
import { BusyIcon } from "#web/memory/busy-icon"
import { Group, LoadFailed } from "#web/spaces/parts"
import type { Go } from "#web/spaces/search"
import { useKeptFocus } from "#web/spaces/use-kept-focus"
import { relativeTime } from "@/apps/text"
import { formatTime } from "@/devices/text"
import { ALL_SPACES, type SpaceChange, type SpaceHistory, type SpaceId, type SpaceView } from "@/spaces/api"
import { actorName, andMore, CHANGES, CHANGES_FAILED, NO_CHANGES, READING_CHANGES, SHOW_OLDER, UNDO } from "@/spaces/text"
import { failureText, useApp } from "@/store"

const MOST_LINES = 10

/** `newest` before what `shown` holds from the same point on, or alone when there may be changes between the two. */
function joined(newest: SpaceHistory, shown: SpaceHistory | null): SpaceHistory {
  const last = newest.changes.at(-1)?.change
  const at = shown?.changes.findIndex(({ change }) => change === last) ?? -1
  return shown === null || at < 0 ? newest : { changes: [...newest.changes, ...shown.changes.slice(at + 1)], more: shown.more }
}

/** The changes of `space`, or of all for null, the newest first and read again whenever the spaces change. `until` leaves
 * out that change and every later one. */
export function useHistory(space: SpaceId | null, until: number | null = null) {
  const client = useApp((state) => state.spacesClient)
  const revision = useApp((state) => state.spaces?.revision)
  const checkSignIn = useApp((state) => state.refresh)
  const [shown, setShown] = useState<SpaceHistory | null>(null)
  const [failed, setFailed] = useState(false)
  const [reading, setReading] = useState(false)
  const [attempt, setAttempt] = useState(0)
  useEffect(() => {
    let current = true
    client.history(space, until).then(
      (newest) => {
        if (!current) return
        setShown((before) => joined(newest, before))
        setFailed(false)
      },
      () => { if (current) setFailed(true) },
    )
    return () => { current = false }
  }, [client, space, until, revision, attempt])
  const showOlder = async (before: number) => {
    setReading(true)
    try {
      const older = await client.history(space, before)
      setShown((now) => (now?.changes.at(-1)?.change === before ? { changes: [...now.changes, ...older.changes], more: older.more } : now))
    } catch (error) {
      const message = failureText(error, checkSignIn)
      if (message !== null) toast.error(message)
    }
    setReading(false)
  }
  return { shown, failed, reading, showOlder, retry: () => setAttempt(attempt + 1) }
}

function Change({ entry: { change, at_ms, actor, lines, undo }, now, go }: { entry: SpaceChange; now: number; go: Go }) {
  const id = useId()
  return (
    <li className="flex items-start gap-3 py-2.5" data-testid="space-change" data-change={change}>
      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
        <ul id={id} className="flex flex-col gap-0.5">
          {lines.slice(0, MOST_LINES).map((line, index) => <li key={index} className="wrap-anywhere">{line}</li>)}
          {lines.length > MOST_LINES && <li className="text-muted-foreground">{andMore(lines.length - MOST_LINES)}</li>}
        </ul>
        <p className="text-xs wrap-anywhere text-muted-foreground">
          {actorName(actor)}, <time dateTime={new Date(at_ms).toISOString()} title={formatTime(at_ms)}>{relativeTime(Math.min(at_ms, now), now)}</time>
        </p>
      </div>
      {undo && (
        <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" aria-describedby={id} onClick={() => go({ undo: change })} data-testid="space-change-undo">
          <Undo2Icon aria-hidden />
          {UNDO}
        </Button>
      )}
    </li>
  )
}

/** Who changed the space and what, and a way back from each change that has one. All spaces shows the changes of all. */
export function ActivityTab({ space, go }: { space: SpaceView; go: Go }) {
  const now = useNow()
  const { shown, failed, reading, showOlder, retry } = useHistory(space.id === ALL_SPACES ? null : space.id)
  const keepFocus = useKeptFocus()
  return (
    <Group title={CHANGES} onFocus={keepFocus}>
      {failed && <div className="py-2"><LoadFailed retry={retry} data-testid="space-changes-failed">{CHANGES_FAILED}</LoadFailed></div>}
      {shown === null ? !failed && <p role="status" className="py-2 text-muted-foreground">{READING_CHANGES}</p> : (
        <>
          {shown.changes.length === 0 && <p className="py-2 text-muted-foreground">{NO_CHANGES}</p>}
          <ol className="flex flex-col divide-y">
            {shown.changes.map((entry) => <Change key={entry.change} entry={entry} now={now} go={go} />)}
          </ol>
          {shown.more && (
            <Button size="sm" variant="outline" className="self-start pointer-coarse:min-h-11" aria-disabled={reading} onClick={() => reading || void showOlder(shown.changes.at(-1)!.change)} data-testid="space-changes-older">
              <BusyIcon busy={reading} icon={ChevronDownIcon} />
              {SHOW_OLDER}
            </Button>
          )}
        </>
      )}
    </Group>
  )
}
