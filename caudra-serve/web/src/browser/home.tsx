import { LoaderCircleIcon, RotateCwIcon, ServerIcon } from "lucide-react"

import type { ClientMessage, ListeningPort } from "@/browser/schema"
import { browserProjectKey } from "@/center/model"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { MachineBadge, Row, Section } from "#web/home/section"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"
import type { RecentPage } from "@/store/browser"
import { Control } from "./control"
import { groupPorts, PORT_ROWS, PortSections, useBrowserProject, useLocalPorts } from "./ports"

export const NO_SERVERS = "No dev servers found. Start one in a terminal, or ask the agent to start one. It appears here within a few seconds."
export const FINDING = "Looking for dev servers…"
export const RECENT_PAGES = "Recent pages"
const NO_RECENTS: RecentPage[] = []
const TIPS = "Type an address above, or ask the agent to open a page. On a page, Grab adds an element to a session and Screenshot adds a capture. The toolbar names the session."

/** What a blank page shows: the servers on the browser's machine to open, this project's first. */
export function BrowserHome({ node, project, scan, send, blocked }: {
  node: NodeId
  project: string
  scan: () => Promise<ListeningPort[]>
  send: (message: ClientMessage) => void
  blocked: string | null
}) {
  const phone = usePhoneLayout()
  const { name, roots } = useBrowserProject(node, project)
  const { ports, error, loading, refresh } = useLocalPorts(scan)
  const recents = useApp((state) => state.browserRecents[browserProjectKey(node, project)] ?? NO_RECENTS)
  const groups = ports && groupPorts(ports, roots)
  const open = (url: string) => send({ type: "navigate", url })
  return (
    <div className="min-h-0 flex-1 overflow-auto" data-testid="browser-home">
      <div className="mx-auto grid w-full max-w-3xl gap-6 p-4 md:p-6">
        <header className="flex min-w-0 items-center gap-2">
          <h1 className="truncate text-lg font-semibold">{name}</h1>
          <MachineBadge node={node} />
          <Control type="button" className="browser-button ml-auto" unavailable={null} aria-label="Refresh dev servers" title="Refresh dev servers" onClick={refresh}>
            {loading ? <LoaderCircleIcon className="animate-spin motion-reduce:animate-none" /> : <RotateCwIcon />}
            <span className="browser-label">Refresh</span>
          </Control>
        </header>
        {error !== null && <Notice tone="danger" role="alert">{error}</Notice>}
        {groups === null ? (
          error === null && <p role="status" className="text-sm text-muted-foreground">{FINDING}</p>
        ) : (
          <>
            {groups.project.length + groups.devServers.length === 0 && <EmptyState icon={ServerIcon}>{NO_SERVERS}</EmptyState>}
            <PortSections groups={groups} unavailable={blocked} open={open} />
          </>
        )}
        <Section
          title={RECENT_PAGES}
          testId="browser-recent-pages"
          rows={recents.map((page) => (
            <Row key={page.url} testId="browser-recent-page" title={page.title || page.url} details={[page.title ? page.url : null]} unavailable={blocked} onOpen={() => open(page.url)} />
          ))}
          limit={PORT_ROWS}
        />
        {!phone && <p className="text-xs text-muted-foreground">{TIPS}</p>}
      </div>
    </div>
  )
}
