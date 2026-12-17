import { Link } from "@tanstack/react-router"
import { useState, type ReactNode } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { RefreshButton, ResourceHeader } from "#web/components/surfaces/panel-header"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { EnvNotices, EnvSections, Section } from "#web/env/env-sections"
import { EMPTY_LENDING_LIST, ENV_UNSUPPORTED, FROM_LENDING_LIST, LOADING_ENV, NODE_ENV_DETAIL, NO_ENTRY, STALE_HUB_ENV, VIEW_ON_HUB } from "@/env/text"
import { entryGroups, inUse, useHubEnv, type HubEnv } from "@/headless/use-hub-env"
import { useNodeEnv, type NodeEnv } from "@/headless/use-node-env"
import { SELF_NODE, type NodeId } from "@/lib/node"

const NONE = "none"

function HubUse({ hub, env }: { hub: HubEnv; env: NodeEnv }) {
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<string | null>(null)
  return <Section title={FROM_LENDING_LIST} testId="env-hub-use">
    {(failure || hub.failure) && <Notice tone="warning" role="alert">{failure ?? hub.failure}</Notice>}
    {!hub.reply && !hub.failure && <p role="status">{LOADING_ENV}</p>}
    {hub.reply?.names.length === 0 && <p className="text-sm text-muted-foreground">{EMPTY_LENDING_LIST} <Link to="/hub/env" className="text-primary hover:underline">{VIEW_ON_HUB}</Link></p>}
    {hub.reply && entryGroups(hub.reply).map((group) => {
      const current = inUse(group)
      return <div key={group.name} className="flex flex-wrap items-center gap-3 py-1">
        <span className="font-mono text-sm">{group.name}</span>
        <Select value={current?.id ?? NONE} disabled={busy || !env.canWrite} onValueChange={async (id) => {
          setBusy(true)
          setFailure(null)
          try {
            const result = await hub.selectEntry(group.name, id === NONE ? null : id)
            if (result.outcome === "stale") setFailure(STALE_HUB_ENV)
            if (result.outcome === "refused") setFailure(result.reason)
          } finally {
            env.reread()
            setBusy(false)
          }
        }}>
          <SelectTrigger aria-label={group.name} size="sm"><SelectValue /></SelectTrigger>
          <SelectContent><SelectItem value={NONE}>{NO_ENTRY}</SelectItem>{group.entries.map((entry) => <SelectItem key={entry.id} value={entry.id}>{entry.label}</SelectItem>)}</SelectContent>
        </Select>
        <Link to="/hub/env" hash={current && `entry-${current.id}`} className="text-xs text-primary hover:underline">{VIEW_ON_HUB}</Link>
      </div>
    })}
  </Section>
}

/** `env` as the page shows it while it loads, once a node turned it down, and once read. */
export function NodeEnvBody({ env, node, children }: { env: NodeEnv; node: NodeId; children?: ReactNode }) {
  const { view } = env
  return (
    <div className="flex flex-col gap-3" data-testid="node-env">
      <EnvNotices env={env} />
      {view.state === "loading" && <p role="status" className="text-muted-foreground">{LOADING_ENV}</p>}
      {view.state === "unsupported" && <Notice tone="info" data-testid="env-unsupported">{ENV_UNSUPPORTED}</Notice>}
      {view.state === "failed" && <Notice tone="danger" role="alert" data-testid="env-unreadable">{view.message}</Notice>}
      {view.state === "ready" && children}
      {view.state === "ready" && <EnvSections env={env} node={node} report={view.reply} />}
    </div>
  )
}

function NodePage({ node, hub }: { node: NodeId; hub?: HubEnv }) {
  const env = useNodeEnv(node, hub?.reload)
  return (
    <div className="flex flex-col gap-3">
      <ResourceHeader description={NODE_ENV_DETAIL}>
        <RefreshButton refresh={() => { void hub?.reload(); env.reread() }} busy={env.busy || env.view.state === "loading"} testId="env-refresh" />
      </ResourceHeader>
      <NodeEnvBody env={env} node={node}>{hub && <HubUse hub={hub} env={env} />}</NodeEnvBody>
    </div>
  )
}

function SelfPage() {
  const hub = useHubEnv()
  return <NodePage node={SELF_NODE} hub={hub} />
}

export function NodeEnvPage({ node }: { node: NodeId }) {
  return node === SELF_NODE ? <SelfPage /> : <NodePage node={node} />
}
