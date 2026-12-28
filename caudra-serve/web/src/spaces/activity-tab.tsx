import { useEffect, useId, useState } from "react"
import { Link } from "@tanstack/react-router"
import { ChevronDownIcon, Undo2Icon } from "lucide-react"
import { toast } from "sonner"

import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { useMachineName } from "#web/computers/held"
import { useNow } from "#web/hooks/use-now"
import { BusyIcon } from "#web/memory/busy-icon"
import { AllowDialog } from "#web/spaces/allow-dialog"
import { Group, LoadFailed } from "#web/spaces/parts"
import type { Go } from "#web/spaces/search"
import { SuggestedLimits } from "#web/spaces/suggested-limits"
import { useKeptFocus } from "#web/spaces/use-kept-focus"
import { relativeTime } from "@/apps/text"
import { formatTime } from "@/devices/text"
import { UNTITLED } from "@/sessions/send-to"
import { ALL_SPACES, type Allowance, type SpaceActivity, type SpaceChange, type SpaceHistory, type SpaceId, type SpacesView, type SpaceView } from "@/spaces/api"
import { allowancesOf, mayHoldComputer, PARTS, type Part } from "@/spaces/model"
import {
  actorName,
  allowIn,
  allowWords,
  andMore,
  BLOCKED_LATELY,
  CHANGES,
  CHANGES_FAILED,
  COMMANDS_NEVER_LIMIT,
  FIRST_USED_IN,
  INSIDE_COMPUTERS,
  LAST_ACTIVE,
  LATEST_COMMANDS,
  NO_CHANGES,
  notCounted,
  NOTHING_BLOCKED,
  NOTHING_USED_YET,
  PAGES_OPENED,
  partTitle,
  READING_CHANGES,
  READING_USED,
  sessionsText,
  SHOW_OLDER,
  showAll,
  spaceLabel,
  UNDO,
  USED_FAILED,
  USED_SO_FAR,
} from "@/spaces/text"
import { failureText, useApp } from "@/store"

const MOST_LINES = 10
const MOST_USES = 10
/** The look of a button that names a space, whose name can take more than one line. */
const SPACE_BUTTON = "relative h-auto min-h-7 max-w-full py-1 whitespace-normal wrap-anywhere pointer-coarse:min-h-11"

/** Hands what `read` answers to `landed`, now and again whenever the spaces or `about` change. */
function useReadAgain<T>(read: () => Promise<T>, landed: (answer: T) => void, about: unknown[]) {
  const revision = useApp((state) => state.spaces?.revision)
  const [failed, setFailed] = useState(false)
  const [attempt, setAttempt] = useState(0)
  useEffect(() => {
    let current = true
    read().then(
      (answer) => {
        if (!current) return
        landed(answer)
        setFailed(false)
      },
      () => { if (current) setFailed(true) },
    )
    return () => { current = false }
  }, [...about, revision, attempt])
  return { failed, retry: () => setAttempt(attempt + 1) }
}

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
  const checkSignIn = useApp((state) => state.refresh)
  const [shown, setShown] = useState<SpaceHistory | null>(null)
  const [reading, setReading] = useState(false)
  const { failed, retry } = useReadAgain(() => client.history(space, until), (newest) => setShown((before) => joined(newest, before)), [client, space, until])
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
  return { shown, failed, reading, showOlder, retry }
}

function Ago({ at, now }: { at: number; now: number }) {
  return <time dateTime={new Date(at).toISOString()} title={formatTime(at)}>{relativeTime(Math.min(at, now), now)}</time>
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
          {actorName(actor)}, <Ago at={at_ms} now={now} />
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

/** Links to a session by its title, within small text. A finger also hits it a little beside the title. */
function SessionLink({ id, title }: { id: string; title: string }) {
  return (
    <Link
      to="/sessions/$sessionId"
      params={{ sessionId: id }}
      className="relative wrap-anywhere text-primary underline-offset-2 hover:underline focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:after:absolute pointer-coarse:after:-inset-x-2 pointer-coarse:after:-inset-y-3.5"
      data-testid="space-session"
    >
      {title || UNTITLED}
    </Link>
  )
}

/** What sessions used of one part of the limits, the first ten until all are asked for. */
function Uses({ part, uses }: { part: Part; uses: SpaceActivity["used"] }) {
  const id = useId()
  const [whole, setWhole] = useState(false)
  const keepFocus = useKeptFocus()
  const shown = whole ? uses : uses.slice(0, MOST_USES)
  return (
    <li className="grid gap-x-3 py-2 sm:grid-cols-[9.5rem_minmax(0,1fr)]" onFocus={keepFocus} data-testid="space-uses" data-part={part}>
      <Sticky className="-mb-px self-start max-sm:-mx-4 max-sm:px-4 sm:data-stuck:border-transparent"><h4 id={id} className="py-1 font-medium">{partTitle(part)}</h4></Sticky>
      <div className="flex min-w-0 flex-col items-start gap-1">
        {part === "websites" && <p className="py-1 text-xs text-muted-foreground">{PAGES_OPENED}</p>}
        <ul className="w-full">
          {shown.map(({ item, sessions, first }) => (
            <li key={item} className="grid grid-cols-[minmax(0,1fr)_auto] items-baseline gap-x-3 py-1 text-xs text-muted-foreground pointer-coarse:py-1.5" data-testid="space-use">
              <span className="font-mono break-all text-foreground">{item}</span>
              <span>{sessionsText(sessions)}</span>
              <p className="col-span-2">{FIRST_USED_IN} <SessionLink {...first} /></p>
            </li>
          ))}
        </ul>
        {shown.length < uses.length && <Button size="sm" variant="outline" className="relative pointer-coarse:min-h-11" aria-describedby={id} onClick={() => setWhole(true)} data-testid="space-uses-all">{showAll(uses.length)}</Button>}
      </div>
    </li>
  )
}

interface Allowing {
  space: SpaceView
  allowance: Allowance
}

function Blocked({ view, entry: { refusal, text, session }, now, allow }: { view: SpacesView; entry: SpaceActivity["blocked"][number]; now: number; allow: (allowing: Allowing) => void }) {
  const id = useId()
  const allowed = allowancesOf(view, refusal)
  return (
    <li className="flex flex-wrap items-start gap-x-3 gap-y-2 py-2.5" data-testid="space-blocked">
      <div className="flex min-w-0 flex-1 basis-60 flex-col gap-0.5">
        <p id={id} className="wrap-anywhere">{text}</p>
        <p className="text-xs text-muted-foreground"><SessionLink {...session} />, {LAST_ACTIVE} <Ago at={session.at} now={now} /></p>
      </div>
      {allowed?.allowances.map((allowance) => (
        <Button key={JSON.stringify(allowance)} size="sm" variant="outline" className={SPACE_BUTTON} aria-describedby={id} onClick={() => allow({ space: allowed.space, allowance })} data-testid="space-allow-start">
          {allowIn(spaceLabel(view, allowed.space.id)!, allowance)}
        </Button>
      ))}
    </li>
  )
}

/** What the sessions of `space` and of the spaces in it used and what was blocked, with an offer to limit it to that. */
function Usage({ view, space }: { view: SpacesView; space: SpaceView }) {
  const now = useNow()
  const nameOf = useMachineName()
  const client = useApp((state) => state.spacesClient)
  const computers = useApp((state) => mayHoldComputer(view, space.id, state))
  const [activity, setActivity] = useState<SpaceActivity | null>(null)
  // `view` also changes without a new revision, once a session spent something.
  const { failed, retry } = useReadAgain(() => client.activity(space.id), setActivity, [client, space.id, view])
  const [allowing, setAllowing] = useState<Allowing | null>(null)
  const keepFocus = useKeptFocus(allowing !== null)
  return (
    <div className="flex flex-col gap-4" tabIndex={-1} onFocus={keepFocus} data-testid="space-usage">
      {failed && <LoadFailed retry={retry} data-testid="space-usage-failed">{USED_FAILED}</LoadFailed>}
      {activity === null ? !failed && <p role="status" className="text-muted-foreground">{READING_USED}</p> : (
        <>
          <SuggestedLimits view={view} space={space} tools={activity.offer?.tools ?? null} />
          <Group title={USED_SO_FAR}>
            {activity.nodes.length > 0 && <p className="pt-2 text-xs text-muted-foreground" data-testid="space-not-counted">{notCounted(activity.nodes.map((node) => nameOf(node)))}</p>}
            {computers && <p className="pt-2 text-xs text-muted-foreground" data-testid="space-computers">{INSIDE_COMPUTERS}</p>}
            {activity.used.length === 0 && <p className="py-2 text-muted-foreground">{NOTHING_USED_YET}</p>}
            <ul className="flex flex-col divide-y">
              {PARTS.map((part) => {
                const uses = activity.used.filter((use) => use.part === part)
                return uses.length > 0 && <Uses key={part} part={part} uses={uses} />
              })}
            </ul>
          </Group>
          {activity.commands.length > 0 && (
            <Group title={LATEST_COMMANDS}>
              <p className="pt-2 text-xs text-muted-foreground">{COMMANDS_NEVER_LIMIT}</p>
              <ol className="flex flex-col gap-1 py-2">
                {activity.commands.map((command) => <li key={command} title={command} className="truncate font-mono text-xs" data-testid="space-command">{command}</li>)}
              </ol>
            </Group>
          )}
          <Group title={BLOCKED_LATELY}>
            {activity.blocked.length === 0 && <p className="py-2 text-muted-foreground">{NOTHING_BLOCKED}</p>}
            <ul className="flex flex-col divide-y">
              {activity.blocked.map((entry) => <Blocked key={JSON.stringify([entry.refusal, entry.session.id])} view={view} entry={entry} now={now} allow={setAllowing} />)}
            </ul>
          </Group>
        </>
      )}
      {allowing && <AllowDialog edit={{ kind: "allow", id: allowing.space.id, allowance: allowing.allowance }} words={allowWords(view, allowing.space, allowing.allowance)} close={() => setAllowing(null)} />}
    </div>
  )
}

/** Who changed the space and what, and a way back from each change that has one. All spaces shows the changes of all. */
function Changes({ space, go }: { space: SpaceView; go: Go }) {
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

/** What the sessions of the space did and who changed it. */
export function ActivityTab({ view, space, go }: { view: SpacesView; space: SpaceView; go: Go }) {
  return (
    <div className="flex flex-col gap-4">
      <Usage view={view} space={space} />
      <Changes space={space} go={go} />
    </div>
  )
}
