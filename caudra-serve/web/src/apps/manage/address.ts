import { useRouter, useRouterState } from "@tanstack/react-router"

export const APP_TABS = ["overview", "triggers", "runs", "tools", "revisions", "source"] as const
export type AppTab = (typeof APP_TABS)[number]

/** What an app's page address keeps: the tab it shows, and the revision and file the Source tab shows. */
export interface AppSearch {
  tab?: AppTab
  revision?: string
  file?: string
}

const named = (value: unknown) => (typeof value === "string" && value !== "" ? value : undefined)

export function appSearch(search: Record<string, unknown>): AppSearch {
  const tab = APP_TABS.find((known) => known === search.tab)
  const revision = named(search.revision)
  const file = named(search.file)
  return { ...(tab && { tab }), ...(revision && { revision }), ...(file && { file }) }
}

/** The app page's address, and a setter that changes the keys it names, an undefined one taken out. It replaces the
 * address, so Back leaves the page. */
export function useAppAddress(): [AppSearch, (change: AppSearch) => void] {
  const router = useRouter()
  const search = useRouterState({ select: (state) => appSearch(state.location.search), structuralSharing: true })
  const change = (next: AppSearch) => void router.navigate({ to: ".", search: (previous: Record<string, unknown>) => ({ ...previous, ...next }), replace: true })
  return [search, change]
}
