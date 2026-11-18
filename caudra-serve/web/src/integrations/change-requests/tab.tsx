import { useCallback, useEffect, useState } from "react"
import { CheckCircleIcon, CircleMinusIcon, ClockIcon, XCircleIcon } from "lucide-react"
import type { CenterTab } from "@/center/model"
import { Button } from "#web/components/ui/button"
import { useApp } from "@/store"
import { ExternalLink, IntegrationFailure, IntegrationMarkdown, PersonLabel } from "../parts"
import { connectionForHost } from "../connection"
import type { Check } from "@/integrations/schema"
import { useIntegrationRead } from "../use-read"
import { useIntegrations } from "../use-integrations"
import { AddToChat, checkText, requestText } from "./add-to-chat"
import { Conversation } from "./conversation"
import { Files } from "./files"
import { MergeControls } from "./merge"
import { CommentBox, ReviewForm } from "./review"
import { RequestBadges } from "./summary"
import { useWrite } from "./use-write"
import { ExtrasProvider, RequestTitle } from "./editing"
import { LabelsRow, ReviewersRow } from "./triage"
import { BranchActions, BranchUpdate, WorkflowApproval } from "./branch-actions"
import { requestNames } from "./naming"
import { CheckoutRequest } from "./checkout"

function Checks({ data, error }: { data: { items: Check[] } | null; error: unknown }) {
  return <>
    {error !== null && <IntegrationFailure error={error} />}
    {!data && !error && <p role="status">Loading checks…</p>}
    {data?.items.length === 0 && <p>No checks.</p>}
    <ul className="space-y-3">{data?.items.map((check, index) => {
      const Icon = check.status !== "completed" ? ClockIcon : check.conclusion === "success" ? CheckCircleIcon : ["failure", "timed_out", "action_required"].includes(check.conclusion ?? "") ? XCircleIcon : CircleMinusIcon
      return <li key={`${check.name}:${index}`} className="space-y-2 rounded border p-3">
        <div className="flex items-center gap-2"><Icon aria-hidden className="size-4" /><ExternalLink url={check.url}>{check.name}</ExternalLink><span className="text-xs">{(check.conclusion ?? check.status).replaceAll("_", " ")}</span></div>
        {check.summary && <IntegrationMarkdown text={check.summary} />}
        {["failure", "timed_out", "action_required"].includes(check.conclusion ?? "") && <AddToChat name={`Check ${check.name}`} text={checkText(check)} />}
      </li>
    })}</ul>
  </>
}

export default function ChangeRequestTab({ id, tab, shown = true }: { id: string; tab: Extract<CenterTab, { kind: "change-request" }>; shown?: boolean }) {
  const { host, repo, number } = tab
  const client = useApp(state => state.integrationsClient)
  const setTitle = useApp(state => state.setChangeRequestTitle)
  const load = useCallback(() => client.detail({ host, repo, number }), [client, host, repo, number])
  const { data, error, refresh } = useIntegrationRead(load, shown, true)
  const catalog = useIntegrations()
  const connection = connectionForHost(catalog.data, host)
  const descriptor = catalog.data?.integrations.find(descriptor => descriptor.id === connection?.integration)
  const capabilities = descriptor?.capabilities
  const { noun, short, sigil } = requestNames(capabilities)
  const loadThreads = useCallback(() => client.threads({ host, repo, number }), [client, host, repo, number])
  const threads = useIntegrationRead(loadThreads, shown && !!capabilities?.review, true)
  const [section, setSection] = useState<"Conversation" | "Checks" | "Files">("Conversation")
  const loadChecks = useCallback(() => client.checks({ host, repo, number }), [client, host, repo, number, data?.head_sha])
  const checks = useIntegrationRead(loadChecks, shown && (section === "Checks" || !!capabilities?.approve_workflows), true)
  const write = useWrite(() => { refresh(); threads.refresh(); checks.refresh() })
  useEffect(() => { if (data) setTitle(id, data.title) }, [data, id, setTitle])
  return <div className="min-h-0 flex-1 space-y-4 overflow-auto p-4 text-sm">
    {error !== null && <><IntegrationFailure error={error} /><Button variant="outline" onClick={refresh}>Retry</Button></>}
    {catalog.error && <IntegrationFailure error={catalog.error} />}
    {write.error !== null && <IntegrationFailure error={write.error} />}
    {threads.error !== null && <IntegrationFailure error={threads.error} />}
    {!data && !error && <p role="status">Loading {noun}…</p>}
    {data && <ExtrasProvider request={tab} detail={data} capabilities={capabilities} login={connection?.account?.login} refresh={() => { refresh(); threads.refresh() }}>
      <header className="space-y-3">
        <RequestTitle title={data.title} number={data.number} sigil={sigil} />
        <div className="flex flex-wrap gap-2"><RequestBadges request={data} /></div>
        <div className="flex flex-wrap items-center gap-3"><PersonLabel person={data.author} /><span className="font-mono">{data.base_ref} ← {data.head_ref}</span><ExternalLink url={data.url}>Open on the web</ExternalLink></div>
        {capabilities && <BranchUpdate request={tab} detail={data} capabilities={capabilities} write={write} />}
        {capabilities && checks.data && <WorkflowApproval request={tab} detail={data} capabilities={capabilities} write={write} checks={checks.data.items} />}
        <AddToChat name={`${short} ${sigil}${data.number}`} text={requestText(data, capabilities)} />
        <CheckoutRequest request={tab} capabilities={capabilities} />
        {descriptor?.capabilities.reviewers && <ReviewersRow request={tab} detail={data} descriptor={descriptor} refresh={refresh} />}
        {descriptor?.capabilities.labels && <LabelsRow request={tab} detail={data} descriptor={descriptor} refresh={refresh} />}
      </header>
      <nav aria-label={`${noun[0]!.toUpperCase()}${noun.slice(1)} sections`} className="flex gap-1 border-b pb-2">
        {(["Conversation", "Checks", "Files"] as const).map(name => <Button key={name} variant={section === name ? "secondary" : "ghost"} aria-pressed={section === name} className="pointer-coarse:min-h-11" onClick={() => setSection(name)}>{name}</Button>)}
      </nav>
      {section === "Conversation" && <div className="space-y-4">
        <Conversation request={data} />
        {capabilities?.review && data.permissions.comment && <CommentBox label="Conversation comment" action="Post comment" busy={write.busy} submit={body => write.run(() => client.comment(tab, body))} />}
        {capabilities?.change_requests && <MergeControls request={tab} detail={data} capabilities={capabilities} write={write} />}
        {capabilities?.change_requests && <BranchActions key={data.head_sha} request={tab} detail={data} capabilities={capabilities} write={write} />}
      </div>}
      {section === "Checks" && <Checks data={checks.data} error={checks.error} />}
      {section === "Files" && <Files tabId={id} request={tab} detail={data} capabilities={capabilities} threads={threads.data?.items ?? []} write={write} shown={shown} service={descriptor?.name} />}
      {capabilities?.review && data.permissions.review && data.state === "open" && <ReviewForm tabId={id} request={tab} write={write} verdicts={data.verdicts} />}
    </ExtrasProvider>}
  </div>
}
