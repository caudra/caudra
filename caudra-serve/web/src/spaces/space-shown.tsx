import { useEffect, useState } from "react"
import { useRouter, useRouterState } from "@tanstack/react-router"
import { LayersIcon } from "lucide-react"

import { EmptyState } from "#web/components/surfaces/empty-state"
import { spentWords } from "#web/spaces/budget-entry"
import { LoadFailed } from "#web/spaces/parts"
import { nextSearch, spacesSearch, type Go } from "#web/spaces/search"
import { useSpaceAddress } from "#web/spaces/space-pages"
import { ALL_SPACES, type SpacesView, type SpaceView } from "@/spaces/api"
import { spaceOf } from "@/spaces/model"
import { READING_SPACES, SPACE_GONE, SPACES_FAILED } from "@/spaces/text"
import { useApp } from "@/store"

/** The space of the address, and what the address says of a dialog. `go` changes the latter and stays on the page. */
export function useSpaceShown() {
  const router = useRouter()
  const view = useApp((state) => state.spaces)
  const id = useSpaceAddress()?.space ?? ALL_SPACES
  const search = useRouterState({ select: (state) => spacesSearch(state.location.search), structuralSharing: true })
  const go: Go = (change, replace = false) => void router.navigate({ to: ".", search: (previous: Record<string, unknown>) => nextSearch(previous, change), replace })
  const shown: { view: SpacesView; space: SpaceView } | null = view === null ? null : ((space) => space && { view, space })(spaceOf(view, id)) ?? null
  return { shown, search, go }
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
  if (failed) return <LoadFailed retry={() => void refreshSpaces()}>{SPACES_FAILED}</LoadFailed>
  if (!gone) return <p role="status" className="text-sm text-muted-foreground">{READING_SPACES}</p>
  return <EmptyState icon={LayersIcon} role="alert" data-testid="space-gone">{SPACE_GONE}</EmptyState>
}

/** What the space and those in it spent today, this week and this month. */
export const SpentHere = ({ space }: { space: SpaceView }) => <p className="text-sm text-muted-foreground tabular-nums" data-testid="spent-here">{spentWords(space.spent_in)}</p>
