import { useEffect, useState } from "react"
import { useShallow } from "zustand/react/shallow"

import { useApp } from "@/store"
import type { CaudraWorktree } from "@/store/center"
import { useHostedWorkbench, type HostedWorkbench } from "./editors"
import { errorMessage } from "@/lib/error-message"
import { CAUDRA_KINDS, READ_ONLY_KIND, type CaudraKind } from "@/workbench/schema"
import { SectionStack } from "./section-stack"
import { Section } from "./source-control/parts"
import { FileTree, type TreeSection } from "./tree"
import { caudraMountsOf, keyOf, useShownFile, worktreeRefOf } from "./use-worktree"

/** The storage id of the split between Caudra's folders, while all of them show. */
export const CAUDRA_SPLIT = "caudra-files-split"
export const CAUDRA_TITLES: Record<CaudraKind, string> = { config: "Config", plans: "Plans", memories: "Memories", scratch: "Scratch", downloads: "Downloads" }

/** Caudra's own folders for the worktree `hosted` shows, as the TUI lists
 * them: its config, the project's plans and memories, and its scratch
 * folder, then its browser's downloads, stacked and each collapsible.
 * Downloads starts collapsed and its files are read-only. Lists them again
 * each time it is `shown` and after the page reconnects. */
export function CaudraPanel({ hosted: { worktree, client }, shown }: { hosted: HostedWorkbench; shown: boolean }) {
  const online = useApp(state => state.connection === "online")
  const setCaudraMounts = useApp(state => state.setCaudraMounts)
  const listed = useApp(state => state.caudraListings[keyOf(worktree)] !== undefined)
  const mounts = useApp(useShallow(state => caudraMountsOf(state, worktree)))
  const [error, setError] = useState<string | null>(null)
  const [attempt, setAttempt] = useState(0)
  useEffect(() => {
    if (!shown || !online) return
    let current = true
    client.caudraMounts().then(
      reply => { if (current) { setError(null); setCaudraMounts(worktreeRefOf(worktree), reply.mounts) } },
      (failure: unknown) => { if (current) setError(errorMessage(failure)) },
    )
    return () => { current = false }
  }, [shown, online, client, attempt])
  const kinds = mounts.map(mount => mount.kind)
  const opened = mounts.filter(mount => mount.kind !== READ_ONLY_KIND)
  const split = kinds.length === CAUDRA_KINDS.length ? CAUDRA_SPLIT : `${CAUDRA_SPLIT}-${kinds.join("-")}`
  return <div className="flex min-h-0 flex-1 flex-col" data-testid="caudra-files">
    {error && <div className="flex shrink-0 items-center border-b"><p role="alert" className="wb-error min-w-0 flex-1">{error}</p><button className="wb-action" onClick={() => setAttempt(count => count + 1)}>Retry</button></div>}
    {listed
      ? <SectionStack key={split} id={split} sections={mounts.map(mount => ({
        id: mount.kind,
        title: CAUDRA_TITLES[mount.kind],
        defaultCollapsed: mount.kind === READ_ONLY_KIND,
        defaultSize: mount === opened.at(-1) ? undefined : `${100 / opened.length}%`,
        render: (open, toggle) => <MountSection mount={mount} shown={shown} section={{ title: CAUDRA_TITLES[mount.kind], open, toggle }} />,
      }))} />
      : !error && <p className="wb-empty">Loading Caudra folders…</p>}
  </div>
}

function MountSection({ mount, shown, section }: { mount: CaudraWorktree; shown: boolean; section: TreeSection }) {
  const hosted = useHostedWorkbench(keyOf(mount))
  const current = useShownFile(mount)
  if (!hosted) return <Section {...section} className="flex-1"><p className="wb-empty">Loading files…</p></Section>
  const readOnly = mount.kind === READ_ONLY_KIND
  return <FileTree hosted={hosted} current={current} shown={shown} order={mount.kind === "plans" || readOnly ? "newest" : "name"} section={section} readOnly={readOnly} />
}
