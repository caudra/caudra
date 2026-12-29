import { useId, useState, type ReactNode } from "react"
import { ArrowLeftIcon, ChevronDownIcon } from "lucide-react"

import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Label } from "#web/components/ui/label"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Section } from "#web/env/env-sections"
import { PageHeader } from "#web/fleet/layout"
import { BusyIcon } from "#web/memory/busy-icon"
import { MemoryLink, useMemoryNavigate, useMemoryTab } from "#web/memory/links"
import { MemoryTopBar } from "#web/memory/quick-search"
import { relativeTime } from "@/apps/text"
import { useMemoryActivity, type ActivityFilter } from "@/headless/use-memory-activity"
import type { MemoryCollections } from "@/headless/use-memory-collections"
import { ACTIVITY_ACTION_KINDS, ACTIVITY_WRITERS, HUB_MEMORY, type MemoryActivityEntry, type MemoryCollection, type MemoryOwner } from "@/memory/api"
import {
  ACTION_FILTER,
  ACTIVITY,
  ACTIVITY_ACTIONS,
  ACTIVITY_DETAIL,
  ACTIVITY_FROM,
  ACTIVITY_IN,
  ACTIVITY_TITLE,
  ACTIVITY_TO,
  ACTIVITY_UNSUPPORTED,
  activityActor,
  ALL,
  BACK_TO_MEMORY,
  collectionTitle,
  deletedCollection,
  LOADING_ACTIVITY,
  NO_ACTIVITY,
  NO_MATCHING_ACTIVITY,
  NONE_READ_YET,
  SHOW_MORE,
  WRITER_FILTER,
  WRITERS,
} from "@/memory/text"

const DATE_TIME = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" })
const DAY = new Intl.DateTimeFormat(undefined, { dateStyle: "full" })
const TIME = new Intl.DateTimeFormat(undefined, { timeStyle: "short" })
const ANY = "all"
const NO_FILTER: ActivityFilter = { action: null, by: null }

/** When something happened: how long ago, with the date and time on hover and for assistive tech. */
export function When({ at }: { at: number }) {
  return <time dateTime={new Date(at).toISOString()} title={DATE_TIME.format(at)}>{relativeTime(at)}</time>
}

/** The entries in the order read, in runs of one local day. A backdated entry starts a run of its own, so a day can
 * show twice, and each run is keyed by where it starts. */
function byDay(entries: readonly MemoryActivityEntry[]) {
  const days: { key: string; day: string; at: number; entries: MemoryActivityEntry[] }[] = []
  for (const [index, entry] of entries.entries()) {
    const day = new Date(entry.at_ms).toDateString()
    const last = days.at(-1)
    if (last?.day === day) last.entries.push(entry)
    else days.push({ key: `${day}/${index}`, day, at: entry.at_ms, entries: [entry] })
  }
  return days
}

interface ListProps {
  owner: MemoryOwner
  /** The collection whose activity shows, moves out of it included, or null for every collection. */
  collection: string | null
  collections: readonly MemoryCollection[]
  /** Reads the activity again whenever it changes. */
  refresh?: unknown
}

function Entry({ owner, entry, place }: { owner: MemoryOwner; entry: MemoryActivityEntry; place: (id: string) => ReactNode }) {
  const name = <span className="font-mono break-all">{entry.name}</span>
  return (
    <li className="flex flex-col gap-0.5 py-2 text-sm" data-testid="memory-activity-entry" data-action={entry.action} data-name={entry.name}>
      <p className="break-words">
        {ACTIVITY_ACTIONS[entry.action]}{" "}
        {entry.present ? <MemoryLink owner={owner} collection={entry.collection} note={entry.name} testId="memory-activity-note">{name}</MemoryLink> : name}{" "}
        {entry.action === "moved"
          ? <>{entry.from && <>{ACTIVITY_FROM} {place(entry.from)} </>}{ACTIVITY_TO} {place(entry.to ?? entry.collection)}</>
          : <>{ACTIVITY_IN} {place(entry.collection)}</>}
      </p>
      <p className="text-xs text-muted-foreground" data-testid="memory-activity-who">
        <time dateTime={new Date(entry.at_ms).toISOString()} title={relativeTime(entry.at_ms)}>{TIME.format(entry.at_ms)}</time> · {activityActor(entry)}
      </p>
    </li>
  )
}

/** One filter of the activity: all, or one value of `values`. */
function FilterSelect<T extends string>({ label, value, values, names, onChange, testId }: { label: string; value: T | null; values: readonly T[]; names: Record<T, string>; onChange: (value: T | null) => void; testId: string }) {
  const id = useId()
  return (
    <div className="flex min-w-40 flex-col gap-1">
      <Label htmlFor={id}>{label}</Label>
      <Select value={value ?? ANY} onValueChange={(picked) => onChange(picked === ANY ? null : (picked as T))}>
        <SelectTrigger id={id} className="pointer-coarse:min-h-11" data-testid={testId}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          <SelectItem value={ANY}>{ALL}</SelectItem>
          {values.map((option) => <SelectItem key={option} value={option}>{names[option]}</SelectItem>)}
        </SelectContent>
      </Select>
    </div>
  )
}

/** What happened to the notes, newest first and by day, of one action or writer when filtered, a page at a time. Each
 * note links to itself while the server says it is still in the entry's collection, and each collection while it
 * exists. */
export function ActivityList({ owner, collection, collections, refresh }: ListProps) {
  const [filter, setFilter] = useState(NO_FILTER)
  const activity = useMemoryActivity(owner, collection, filter, refresh)
  const byId = new Map(collections.map((listed) => [listed.id, listed]))
  const place = (id: string) => {
    const listed = byId.get(id)
    return listed
      ? <MemoryLink owner={owner} collection={id} testId="memory-activity-collection">{collectionTitle(listed, collections)}</MemoryLink>
      : <span className="font-mono" data-testid="memory-activity-deleted">{deletedCollection(id)}</span>
  }
  const { view } = activity
  const filtered = filter.action !== null || filter.by !== null
  return (
    <div className="flex flex-col gap-3" data-testid="memory-activity">
      <div className="flex flex-wrap gap-2">
        <FilterSelect label={ACTION_FILTER} value={filter.action} values={ACTIVITY_ACTION_KINDS} names={ACTIVITY_ACTIONS} onChange={(action) => setFilter({ ...filter, action })} testId="memory-activity-action" />
        <FilterSelect label={WRITER_FILTER} value={filter.by} values={ACTIVITY_WRITERS} names={WRITERS} onChange={(by) => setFilter({ ...filter, by })} testId="memory-activity-by" />
      </div>
      {view.state === "loading" && <p role="status" className="text-sm text-muted-foreground">{LOADING_ACTIVITY}</p>}
      {view.state === "unsupported" && <Notice tone="info" data-testid="memory-activity-unsupported">{ACTIVITY_UNSUPPORTED}</Notice>}
      {view.state === "failed" && <Notice tone="danger" role="alert" data-testid="memory-activity-failed">{view.message}</Notice>}
      {view.state === "ready" && activity.entries.length === 0 && (
        activity.hasMore ? <p className="text-sm text-muted-foreground">{NONE_READ_YET}</p> : <EmptyState compact>{filtered ? NO_MATCHING_ACTIVITY : NO_ACTIVITY}</EmptyState>
      )}
      {view.state === "ready" && byDay(activity.entries).map((day) => (
        <section key={day.key} className="flex flex-col" data-testid="memory-activity-day">
          <Sticky className="-mx-4 -mt-1 -mb-px px-4 pt-1 data-stuck:border-transparent">
            <h3 className="border-b pb-1 text-xs font-medium text-muted-foreground">{DAY.format(day.at)}</h3>
          </Sticky>
          <ol className="flex flex-col divide-y">
            {day.entries.map((entry, index) => <Entry key={`${entry.at_ms}/${index}`} owner={owner} entry={entry} place={place} />)}
          </ol>
        </section>
      ))}
      {activity.moreFailure && <Notice tone="danger" role="alert">{activity.moreFailure}</Notice>}
      {view.state === "ready" && activity.hasMore && (
        <Button size="sm" variant="outline" disabled={activity.loadingMore} onClick={() => void activity.showMore()} className="self-start pointer-coarse:min-h-11" data-testid="memory-activity-more">
          <BusyIcon busy={activity.loadingMore} icon={ChevronDownIcon} />{SHOW_MORE}
        </Button>
      )}
    </div>
  )
}

/** The activity under a page's other sections. */
export function ActivitySection(props: ListProps) {
  return (
    <Section title={ACTIVITY} detail={props.collection === null ? ACTIVITY_DETAIL : undefined} testId="memory-activity-section">
      <ActivityList {...props} />
    </Section>
  )
}

/** Every collection's activity on the hub, which the hub's Memory page shows in place of its collections. */
export function HubActivity({ memory }: { memory: MemoryCollections }) {
  const navigate = useMemoryNavigate(HUB_MEMORY)
  const tab = useMemoryTab(HUB_MEMORY)
  return (
    <div className="flex flex-col gap-4" data-testid="memory-activity-page">
      <MemoryTopBar owner={HUB_MEMORY} collections={memory.collections}>
        <Button size="sm" variant="ghost" className="pointer-coarse:min-h-11" onClick={() => navigate.list(tab)} data-testid="memory-back">
          <ArrowLeftIcon />{BACK_TO_MEMORY}
        </Button>
      </MemoryTopBar>
      <PageHeader title={ACTIVITY_TITLE} topic="memory" description={ACTIVITY_DETAIL} />
      <ActivityList owner={HUB_MEMORY} collection={null} collections={memory.collections} />
    </div>
  )
}
