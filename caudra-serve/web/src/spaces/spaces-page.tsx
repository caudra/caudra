import { useContext, useEffect, useLayoutEffect, useRef, useState, type Ref, type RefObject } from "react"
import { Link, useRouter, useRouterState } from "@tanstack/react-router"
import { cn } from "cn"
import { ArrowLeftIcon, LayersIcon, PlusIcon } from "lucide-react"

import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "#web/components/ui/tabs"
import { focusDropped } from "#web/composer/use-announcer"
import { PageHeader } from "#web/fleet/layout"
import { ActivityTab } from "#web/spaces/activity-tab"
import { ContentsTab } from "#web/spaces/contents-tab"
import { DeleteSpaceDialog } from "#web/spaces/delete-space-dialog"
import { LimitDialog } from "#web/spaces/limit-dialog"
import { LimitsTab } from "#web/spaces/limits-tab"
import { NewSpaceDialog } from "#web/spaces/new-space-dialog"
import { LoadFailed } from "#web/spaces/parts"
import { DEFAULT_TAB, nextSearch, SPACE_TABS, SPACES_PAGE, spacesSearch, type Go, type SpacesSearch } from "#web/spaces/search"
import { SpaceMenu } from "#web/spaces/space-menu"
import { CountPills, PausedPill, SpaceTree, useSpaceCounts } from "#web/spaces/space-tree"
import { UndoDialog } from "#web/spaces/undo-dialog"
import { ALL_SPACES, type SpaceId, type SpacesView, type SpaceView } from "@/spaces/api"
import { pausedBy, spaceOf, type SpaceCounts } from "@/spaces/model"
import {
  BACK_TO_SPACES,
  CHANGE_ON_HUB,
  DETAILS,
  KEEP_WORK_APART,
  LIMIT_EVERYTHING,
  machineNotes,
  managedBy,
  NEW_SPACE,
  pausedByText,
  READING_SPACES,
  SHOW_SESSIONS,
  SPACE_GONE,
  SPACES,
  SPACES_DETAIL,
  SPACES_FAILED,
  TAB_NAMES,
  WHAT_SPACES_DO,
} from "@/spaces/text"
import { remoteMachines, StoreContext, useApp } from "@/store"

/** Opens the dialog for a new space inside `parent`. */
type Create = (parent: SpaceId) => void

/** What a space is for, while there is none. */
function NoSpaces({ create, go }: { create: Create | null; go: Go }) {
  const actions = create && (
    <div className="flex flex-wrap justify-center gap-2">
      <Button className="pointer-coarse:min-h-11" onClick={() => create(ALL_SPACES)}><PlusIcon aria-hidden />{NEW_SPACE}</Button>
      <Button variant="outline" className="pointer-coarse:min-h-11" onClick={() => go({ space: ALL_SPACES })}>{LIMIT_EVERYTHING}</Button>
    </div>
  )
  return (
    <EmptyState icon={LayersIcon} className="gap-3 py-16" action={actions} data-testid="spaces-empty">
      <span role="heading" aria-level={2} className="mb-1 block text-base font-medium text-foreground">{KEEP_WORK_APART}</span>
      <span className="block max-w-prose">{WHAT_SPACES_DO}</span>
    </EmptyState>
  )
}

function SpaceHeader({ ref, view, space, counts, create, remove }: { ref: Ref<HTMLElement>; view: SpacesView; space: SpaceView; counts: SpaceCounts; create: Create | null; remove: () => void }) {
  const paused = pausedBy(view, space.id)
  const pickProject = useApp((state) => state.pickProject)
  const pickSpace = useApp((state) => state.pickSpace)
  return (
    <header ref={ref} className="flex scroll-mt-40 flex-wrap items-center gap-x-3 gap-y-2">
      <div className="min-w-0 flex-1 basis-40">
        <h2 className="text-base font-semibold wrap-anywhere">{space.name}</h2>
        {space.path !== space.name && <p className="text-xs wrap-anywhere text-muted-foreground" data-testid="space-path">{space.path}</p>}
      </div>
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        {paused !== null && <PausedPill label={paused.id === space.id ? undefined : pausedByText(paused.name)} />}
        {counts.running + counts.waiting > 0 && (
          <Link to="/" title={SHOW_SESSIONS} onClick={() => (space.id === ALL_SPACES ? pickProject(null) : pickSpace(space.id))} className="flex items-center gap-1.5 rounded-lg focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11" data-testid="space-counts">
            <CountPills counts={counts} />
          </Link>
        )}
        {create && <SpaceMenu view={view} space={space} create={create} remove={remove} />}
      </div>
    </header>
  )
}

function MachineNotes({ view, space }: { view: SpacesView; space: SpaceView }) {
  const machines = remoteMachines({ nodeListing: useApp((state) => state.nodeListing) })
  const notes = machines.flatMap((machine) => machineNotes(view, space.id, machine))
  if (notes.length === 0) return null
  return <Notice tone="warning" data-testid="space-machines">{notes.map((note) => <p key={note}>{note}</p>)}</Notice>
}

/** Stands where the details of a space would, while the page does not know it. The space can be newer than what was read,
 * so another read decides whether it is gone. */
function UnknownSpace() {
  const refreshSpaces = useApp((state) => state.refreshSpaces)
  const failed = useApp((state) => state.spacesError !== null)
  const [gone, setGone] = useState(false)
  useEffect(() => {
    let current = true
    void refreshSpaces().then(() => { if (current) setGone(true) })
    return () => { current = false }
  }, [refreshSpaces])
  if (failed) return null
  if (!gone) return <p role="status" className="text-muted-foreground">{READING_SPACES}</p>
  return <EmptyState icon={LayersIcon} role="alert" data-testid="space-gone">{SPACE_GONE}</EmptyState>
}

interface SpacesProps {
  view: SpacesView
  search: SpacesSearch
  /** Null on a machine that takes its spaces from a hub. */
  create: Create | null
  go: Go
}

/** What the space `id` holds and allows. The dialog that deletes it stays when the space goes, until it shows where
 * everything went. */
function Details({ ref, header, id, counts, view, search, create, go }: SpacesProps & { ref: RefObject<HTMLElement | null>; header: Ref<HTMLElement>; id: SpaceId; counts: SpaceCounts }) {
  const [deleting, setDeleting] = useState<SpaceView | null>(null)
  const space = spaceOf(view, id)
  const unknown = space === undefined && deleting === null
  const tabs = SPACE_TABS.filter((tab) => tab !== "contents" || id !== ALL_SPACES)
  const tab = tabs.find((known) => known === search.tab) ?? DEFAULT_TAB
  // What had the focus may have gone with the space.
  useLayoutEffect(() => { if (unknown && focusDropped()) ref.current?.focus({ preventScroll: true }) }, [unknown])
  return (
    <section ref={ref} tabIndex={-1} aria-label={space?.name ?? DETAILS} className={cn("flex min-w-0 flex-col gap-4 rounded-xl border p-4 outline-none", search.space === undefined && "max-lg:hidden")} data-testid="space-details" data-space={space?.id}>
      <Button variant="ghost" size="sm" className="-ml-2 self-start lg:hidden pointer-coarse:min-h-11" onClick={() => go({ space: undefined, edit: undefined })} data-testid="spaces-back">
        <ArrowLeftIcon />
        {BACK_TO_SPACES}
      </Button>
      {unknown && <UnknownSpace />}
      {space !== undefined && (
        <>
          <SpaceHeader ref={header} view={view} space={space} counts={counts} create={create} remove={() => setDeleting(space)} />
          <MachineNotes view={view} space={space} />
          <Tabs value={tab} onValueChange={(value) => go({ tab: tabs.find((known) => known === value) })} className="gap-4">
            <TabsList variant="line" aria-label={DETAILS} className="w-full justify-start border-b pointer-coarse:h-11">
              {tabs.map((known) => <TabsTrigger key={known} value={known} className="flex-none px-2.5 pointer-coarse:min-h-11" data-testid={`space-tab-${known}`}>{TAB_NAMES[known]}</TabsTrigger>)}
            </TabsList>
            <TabsContent value="limits"><LimitsTab view={view} space={space} edit={create && ((part) => go({ edit: part }))} /></TabsContent>
            <TabsContent value="contents"><ContentsTab view={view} space={space} /></TabsContent>
            <TabsContent value="activity"><ActivityTab view={view} space={space} go={go} /></TabsContent>
          </Tabs>
          {search.edit !== undefined && create && <LimitDialog key={search.edit} view={view} space={space} part={search.edit} close={() => go({ edit: undefined }, true)} />}
        </>
      )}
      {deleting !== null && <DeleteSpaceDialog view={view} space={space ?? deleting} close={() => setDeleting(null)} go={go} />}
    </section>
  )
}

/** The spaces as a tree beside the details of one, All spaces unless the address names another. A phone shows one of the
 * two at a time. */
function Spaces({ view, search, create, go }: SpacesProps) {
  const items = useApp((state) => state.spaceItems)
  const counts = useSpaceCounts(view)
  const tree = useRef<HTMLDivElement>(null)
  const details = useRef<HTMLElement>(null)
  const header = useRef<HTMLElement>(null)
  const chosen = search.space
  const lastChosen = useRef(chosen)
  const id = chosen ?? ALL_SPACES
  // The page stays scrolled where it was, so what opens has to be brought into view: a space with its row, or that row
  // on the way back.
  useEffect(() => {
    const opened = chosen ?? lastChosen.current
    lastChosen.current = chosen
    if (opened === undefined) return
    const row = tree.current?.querySelector<HTMLElement>(`[data-space="${CSS.escape(opened)}"]`)
    if (chosen === undefined) (row ?? tree.current)?.focus()
    else {
      details.current?.focus({ preventScroll: true })
      header.current?.scrollIntoView({ block: "nearest" })
      row?.scrollIntoView({ block: "nearest" })
    }
  }, [chosen])
  return (
    <div className="grid items-start gap-4 text-sm lg:grid-cols-[minmax(0,4fr)_minmax(0,5fr)]">
      <div ref={tree} tabIndex={-1} className={cn("rounded-xl border outline-none lg:sticky lg:top-4 lg:max-h-[calc(100dvh-5rem)] lg:scroll-py-12 lg:overflow-y-auto", chosen !== undefined && "max-lg:hidden")}>
        <SpaceTree view={view} counts={counts} items={items?.items ?? []} selected={id} />
      </div>
      <Details key={id} ref={details} header={header} id={id} counts={counts[id]} view={view} search={search} create={create} go={go} />
    </div>
  )
}

/** The spaces of this hub: what each holds, what its agents may use and spend, and who changed it. The address holds the
 * space, the tab and the open dialog, so Back and a link find them again. */
export function SpacesPage() {
  const router = useRouter()
  const store = useContext(StoreContext)!
  const search = useRouterState({ select: (state) => spacesSearch(state.location.search), structuralSharing: true })
  const view = useApp((state) => state.spaces)
  const failed = useApp((state) => state.spacesError !== null)
  const [parent, setParent] = useState<SpaceId | null>(null)
  const { watchSpaces, refreshSpaces, refreshSpaceItems, refreshNodes } = store.getState()
  const revision = view?.revision
  const go: Go = (change, replace = false) => void router.navigate({ to: SPACES_PAGE, search: (previous) => nextSearch(previous, change), replace })

  useEffect(() => watchSpaces(), [store])
  useEffect(() => { if (revision !== undefined) void refreshSpaceItems() }, [store, revision])
  useEffect(() => { if (store.getState().nodeListing === null) void refreshNodes() }, [store])

  const empty = view !== null && !view.used && search.space === undefined
  const create = view === null || view.managed_by !== null ? null : setParent
  return (
    <div className="flex flex-col gap-4" data-testid="spaces">
      <PageHeader
        title={SPACES}
        topic="spaces"
        description={SPACES_DETAIL}
        actions={create && !empty && <Button size="sm" className="pointer-coarse:min-h-11" onClick={() => create(ALL_SPACES)} data-testid="space-new-start"><PlusIcon aria-hidden />{NEW_SPACE}</Button>}
      />
      {failed && <LoadFailed retry={() => void refreshSpaces()} data-testid="spaces-failed">{SPACES_FAILED}</LoadFailed>}
      {view === null ? !failed && <p role="status" className="text-sm text-muted-foreground">{READING_SPACES}</p> : (
        <>
          {view.managed_by !== null && (
            <Notice tone="info" data-testid="spaces-managed">
              <p className="font-medium text-foreground">{managedBy(view.managed_by)}</p>
              <p>{CHANGE_ON_HUB}</p>
            </Notice>
          )}
          {empty ? <NoSpaces create={create} go={go} /> : <Spaces view={view} search={search} create={create} go={go} />}
          {parent !== null && <NewSpaceDialog view={view} parent={parent} close={() => setParent(null)} go={go} />}
        </>
      )}
      {search.undo !== undefined && view !== null && <UndoDialog key={search.undo} change={search.undo} close={() => go({ undo: undefined }, true)} />}
    </div>
  )
}
