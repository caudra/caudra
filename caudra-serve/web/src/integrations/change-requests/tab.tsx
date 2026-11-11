import { useCallback, useEffect, useState } from "react"
import { CheckCircleIcon, CircleMinusIcon, ClockIcon, XCircleIcon } from "lucide-react"
import type { CenterTab } from "@/center/model"
import { Button } from "@/components/ui/button"
import { useApp } from "@/store"
import { ExternalLink, IntegrationFailure, IntegrationMarkdown, PersonLabel } from "../parts"
import type { RequestRef } from "../schema"
import { useIntegrationRead } from "../use-read"
import { Conversation } from "./conversation"
import { RequestBadges } from "./summary"

function Checks({ host, repo, number }: RequestRef) {
  const client = useApp(state => state.integrationsClient)
  const load = useCallback(() => client.checks({ host, repo, number }), [client, host, repo, number])
  const { data, error } = useIntegrationRead(load, true, true)
  return <>
    {error !== null && <IntegrationFailure error={error} />}
    {!data && !error && <p role="status">Loading checks…</p>}
    {data?.items.length === 0 && <p>No checks.</p>}
    <ul className="space-y-3">{data?.items.map((check, index) => {
      const Icon = check.status !== "completed" ? ClockIcon : check.conclusion === "success" ? CheckCircleIcon : ["failure", "timed_out", "action_required"].includes(check.conclusion ?? "") ? XCircleIcon : CircleMinusIcon
      return <li key={`${check.name}:${index}`} className="space-y-2 rounded border p-3">
        <div className="flex items-center gap-2"><Icon aria-hidden className="size-4" /><ExternalLink url={check.url}>{check.name}</ExternalLink><span className="text-xs">{(check.conclusion ?? check.status).replaceAll("_", " ")}</span></div>
        {check.summary && <IntegrationMarkdown text={check.summary} />}
      </li>
    })}</ul>
  </>
}

function Files({ host, repo, number }: RequestRef) {
  const client = useApp(state => state.integrationsClient)
  const load = useCallback(() => client.files({ host, repo, number }), [client, host, repo, number])
  const { data, error } = useIntegrationRead(load, true, true)
  return <>
    {error !== null && <IntegrationFailure error={error} />}
    {!data && !error && <p role="status">Loading files…</p>}
    <ul className="divide-y">{data?.items.map(file => <li key={file.path} className="flex flex-wrap items-center gap-2 py-2 text-sm">
      <span className="break-all font-mono">{file.path}</span><span>{file.status}</span><span className="text-(--git-added)">+{file.additions}</span><span className="text-destructive">−{file.deletions}</span>{file.binary && <span>Binary</span>}
    </li>)}</ul>
    {data?.truncated && <p className="text-sm text-muted-foreground">The file list is truncated.</p>}
  </>
}

export default function ChangeRequestTab({ id, tab }: { id: string; tab: Extract<CenterTab, { kind: "change-request" }> }) {
  const { host, repo, number } = tab
  const client = useApp(state => state.integrationsClient)
  const setTitle = useApp(state => state.setChangeRequestTitle)
  const load = useCallback(() => client.detail({ host, repo, number }), [client, host, repo, number])
  const { data, error, refresh } = useIntegrationRead(load, true, true)
  const [section, setSection] = useState<"Conversation" | "Checks" | "Files">("Conversation")
  useEffect(() => { if (data) setTitle(id, data.title) }, [data, id, setTitle])
  return <div className="min-h-0 flex-1 space-y-4 overflow-auto p-4 text-sm">
    {error !== null && <><IntegrationFailure error={error} /><Button variant="outline" onClick={refresh}>Retry</Button></>}
    {!data && !error && <p role="status">Loading pull request…</p>}
    {data && <>
      <header className="space-y-3">
        <h1 className="text-xl font-semibold">#{data.number} {data.title}</h1>
        <div className="flex flex-wrap gap-2"><RequestBadges request={data} /></div>
        <div className="flex flex-wrap items-center gap-3"><PersonLabel person={data.author} /><span className="font-mono">{data.base_ref} ← {data.head_ref}</span><ExternalLink url={data.url}>Open on the web</ExternalLink></div>
      </header>
      <nav aria-label="Pull request sections" className="flex gap-1 border-b pb-2">
        {(["Conversation", "Checks", "Files"] as const).map(name => <Button key={name} variant={section === name ? "secondary" : "ghost"} aria-pressed={section === name} className="pointer-coarse:min-h-11" onClick={() => setSection(name)}>{name}</Button>)}
      </nav>
      {section === "Conversation" && <Conversation request={data} />}
      {section === "Checks" && <Checks {...tab} />}
      {section === "Files" && <Files {...tab} />}
    </>}
  </div>
}
