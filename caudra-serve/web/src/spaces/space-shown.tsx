import { useEffect, useState } from "react"
import { Link, useRouter, useRouterState } from "@tanstack/react-router"
import { LayersIcon } from "lucide-react"

import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { spentWords } from "#web/spaces/budget-entry"
import { LoadFailed } from "#web/spaces/parts"
import { nextSearch, spacesSearch, type Go, type SpacesSearch } from "#web/spaces/search"
import { OVERVIEW, useSpaceAddress } from "#web/spaces/space-pages"
import { ALL_SPACES, type SpaceId, type SpacesView, type SpaceView } from "@/spaces/api"
import { spaceOf } from "@/spaces/model"
import { BACK_TO_SPACES, CHANGE_ON_HUB, machineNotes, managedBy, READING_SPACES, SPACE_GONE, SPACES_FAILED } from "@/spaces/text"
import { remoteMachines, useApp } from "@/store"

/** The space of the address, and what the address says of a dialog. `go` changes the latter and stays on the page. Null
 * while the space is not known, which the layout says in place of the page. */
export function useSpaceShown(): { view: SpacesView; space: SpaceView; search: SpacesSearch; go: Go } | null {
  const router = useRouter()
  const view = useApp((state) => state.spaces)
  const id = useSpaceAddress()?.space ?? ALL_SPACES
  const search = useRouterState({ select: (state) => spacesSearch(state.location.search), structuralSharing: true })
  const go: Go = (change, replace = false) => void router.navigate({ to: ".", search: (previous: Record<string, unknown>) => nextSearch(previous, change), replace })
  const space = view === null ? undefined : spaceOf(view, id)
  return view && space ? { view, space, search, go } : null
}

/** Stands where the page of a space would, while the space is not known. It can be newer than what was read, so another
 * read decides whether it is gone. */
export function UnknownSpace() {
  const refreshSpaces = useApp((state) => state.refreshSpaces)
  const failed = useApp((state) => state.spacesError !== null)
  const [gone, setGone] = useState(false)
  useEffect(() => {
    let current = true
    void refreshSpaces().then(() => { if (current) setGone(true) })
    return () => { current = false }
  }, [refreshSpaces])
  if (failed) return <LoadFailed retry={() => void refreshSpaces()} data-testid="spaces-failed">{SPACES_FAILED}</LoadFailed>
  if (!gone) return <p role="status" className="text-sm text-muted-foreground">{READING_SPACES}</p>
  return (
    <EmptyState icon={LayersIcon} role="alert" data-testid="space-gone" action={<Button asChild variant="outline" className="pointer-coarse:min-h-11"><Link to={OVERVIEW}>{BACK_TO_SPACES}</Link></Button>}>
      {SPACE_GONE}
    </EmptyState>
  )
}

/** Says which hub this machine takes its spaces from, as they can only be changed there. */
export function ManagedNotice() {
  const hub = useApp((state) => state.spaces?.managed_by ?? null)
  if (hub === null) return null
  return (
    <Notice tone="info" data-testid="spaces-managed">
      <p className="font-medium text-foreground">{managedBy(hub)}</p>
      <p>{CHANGE_ON_HUB}</p>
    </Notice>
  )
}

/** What keeps linked machines from following the space `id` as this hub has it. */
export function MachineNotes({ view, id }: { view: SpacesView; id: SpaceId }) {
  const machines = remoteMachines({ nodeListing: useApp((state) => state.nodeListing) })
  const notes = machines.flatMap((machine) => machineNotes(view, id, machine))
  if (notes.length === 0) return null
  return <Notice tone="warning" data-testid="space-machines">{notes.map((note) => <p key={note}>{note}</p>)}</Notice>
}

/** What the space and those in it spent today, this week and this month. */
export const SpentHere = ({ space }: { space: SpaceView }) => <p className="text-sm text-muted-foreground tabular-nums" data-testid="spent-here">{spentWords(space.spent_in)}</p>
