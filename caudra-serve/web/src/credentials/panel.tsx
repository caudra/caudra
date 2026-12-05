import { CircleCheckIcon, CircleGaugeIcon, CircleOffIcon, CircleSlashIcon, KeyRoundIcon, MonitorIcon, NetworkIcon, PinIcon, RefreshCwIcon, ServerIcon, type LucideIcon } from "lucide-react"
import { cn } from "cn"

import type { Credential, ProviderCredentials } from "@/credentials/api"
import type { NodeCredentials } from "@/credentials/fleet"
import { credentialName, credentialStates, LEND_ONLY, LEND_ONLY_DETAIL, listedAge, NO_CREDENTIALS, NODE_NO_CREDENTIALS, readingAge, sessionUsage, type Thresholds } from "@/credentials/usage"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { QuotaWindowRow } from "#web/credentials/quota-bar"
import { DetailList, DetailRow, DetailSection } from "#web/components/surfaces/details"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { useFleetCredentials } from "@/headless/use-credentials"
import { useApp } from "@/store"

export const CREDENTIALS_DETAIL = "Provider quotas on this server and on each node it manages, machine by machine."
export const UNPRICED_TURNS = "Some turns have no reported price."
export const OPEN_NODES = "Open Nodes"
const STATE_PILLS: Record<Credential["state"], { tone: PillTone; icon: LucideIcon }> = {
  healthy: { tone: "ok", icon: CircleCheckIcon },
  low: { tone: "warn", icon: CircleGaugeIcon },
  spent: { tone: "error", icon: CircleSlashIcon },
  signed_out: { tone: "muted", icon: CircleOffIcon },
  hub_unreachable: { tone: "warn", icon: CircleOffIcon },
}

function CredentialCard({ credential, thresholds }: { credential: Credential; thresholds: Thresholds }) {
  const { tone, icon } = STATE_PILLS[credential.state]
  return (
    <ListCard
      icon={KeyRoundIcon}
      title={credentialName(credential)}
      pills={
        <>
          <StatusPill size="sm" tone={tone} icon={icon} label={credentialStates[credential.state]} />
          {credential.pinned && <StatusPill size="sm" icon={PinIcon} label="Pinned" />}
          {credential.lend_only && <StatusPill size="sm" label={LEND_ONLY} title={LEND_ONLY_DETAIL} />}
        </>
      }
      meta={[credential.plan, readingAge(credential.reading_age_secs)].filter(Boolean).join(" · ")}
    >
      {credential.windows.map((window) => (
        <div key={window.label} className="mt-2">
          <QuotaWindowRow credential={credentialName(credential)} label={window.label} used={window.used_percent} resetsAt={window.resets_at} thresholds={thresholds} />
        </div>
      ))}
    </ListCard>
  )
}

function ProvidersList({ providers }: { providers: ProviderCredentials[] }) {
  return providers.map((provider) => (
    <section key={provider.provider} aria-label={provider.name} className="flex flex-col gap-2">
      <h4 className="flex items-center gap-2 font-medium">
        {provider.name}
        {provider.auto && <StatusPill size="sm" label="Auto" />}
      </h4>
      <ul className="flex flex-col gap-2">
        {provider.credentials.map((credential) => (
          <CredentialCard key={credential.name} credential={credential} thresholds={provider} />
        ))}
      </ul>
    </section>
  ))
}

/** One machine's credentials, under its name once the server lists more than its own. `onOpen` shows the machine's own page. */
export function MachineCredentials({ row, named, onOpen }: { row: NodeCredentials; named: boolean; onOpen?: (node: NodeId) => void }) {
  const { credentials, problem, readAt } = row
  const own = row.node === SELF_NODE
  const content = (
    <>
      {problem && <Notice tone={problem.failed ? "danger" : "info"} role={problem.failed ? "alert" : "status"}>{problem.text}</Notice>}
      {problem && credentials && readAt !== null && <p className="text-xs text-muted-foreground">{listedAge(readAt)}</p>}
      {credentials?.providers.length === 0 && <EmptyState icon={KeyRoundIcon}>{own ? NO_CREDENTIALS : NODE_NO_CREDENTIALS}</EmptyState>}
      {credentials && <ProvidersList providers={credentials.providers} />}
    </>
  )
  if (!named) return content
  const Icon = own ? ServerIcon : MonitorIcon
  return (
    <section aria-label={row.label} data-testid="machine-credentials" className="flex flex-col gap-3">
      <h3 className="flex items-center gap-2 text-sm font-semibold">
        <Icon aria-hidden className="size-4 text-muted-foreground" />
        {onOpen ? (
          <button type="button" className="min-w-0 text-left break-words underline-offset-2 hover:underline pointer-coarse:min-h-11" onClick={() => onOpen(row.node)} data-testid="open-machine-credentials">{row.label}</button>
        ) : row.label}
      </h3>
      {content}
    </section>
  )
}

/** A quick look at every machine's quotas. `openNode` shows one machine's credentials page, and `openNodes` the Nodes page. */
export default function CredentialsPanel({ close, onCloseAutoFocus, openNode, openNodes }: { close: () => void; onCloseAutoFocus: (event: Event) => void; openNode?: (node: NodeId) => void; openNodes?: () => void }) {
  const { nodes, sources, busy, refresh } = useFleetCredentials()
  const named = (sources?.length ?? 0) > 1
  const totals = useApp((state) => (state.activeSessionId ? state.sessions[state.activeSessionId]?.totals : undefined))
  const facts = sessionUsage(totals)
  return (
    <Dialog open onOpenChange={(open) => { if (!open) close() }}>
      <DialogContent className="sm:max-w-lg" onCloseAutoFocus={onCloseAutoFocus}>
        <DialogHeader>
          <div className="flex items-center gap-1 pr-8">
            <DialogTitle>Credentials</DialogTitle>
            <Button size="icon-sm" variant="ghost" className="ml-auto pointer-coarse:size-11" disabled={busy} aria-label="Refresh" title="Refresh" onClick={refresh}>
              <RefreshCwIcon className={cn(busy && "animate-spin motion-reduce:animate-none")} />
            </Button>
            {openNodes && (
              <Button size="icon-sm" variant="ghost" className="pointer-coarse:size-11" aria-label={OPEN_NODES} title={OPEN_NODES} onClick={openNodes} data-testid="credentials-open-nodes">
                <NetworkIcon />
              </Button>
            )}
          </div>
          <DialogDescription>{CREDENTIALS_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-5">
          {!nodes && <p role="status" className="text-muted-foreground">Loading credentials…</p>}
          {nodes?.map((row) => <MachineCredentials key={row.node} row={row} named={named} onOpen={openNode} />)}
          {facts.length > 0 && (
            <DetailSection title="Session usage">
              <DetailList>
                {facts.map((fact) => (
                  <DetailRow key={fact.label} name={fact.label}>
                    <span className="tabular-nums">{fact.value}</span>
                  </DetailRow>
                ))}
              </DetailList>
              {totals && totals.priced < totals.reports && <p className="text-xs text-muted-foreground">{UNPRICED_TURNS}</p>}
            </DetailSection>
          )}
        </DialogBody>
      </DialogContent>
    </Dialog>
  )
}
