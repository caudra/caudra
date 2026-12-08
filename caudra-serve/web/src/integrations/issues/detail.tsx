import { lazy, Suspense, useCallback, useState } from "react"
import { useRouter } from "@tanstack/react-router"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { useApp } from "@/store"
import { AddToSession, textAttachment } from "../change-requests/add-to-session"
import { ExternalLink, IntegrationFailure, IntegrationMarkdown, PersonLabel } from "../parts"
import { useIntegrationRead } from "../use-read"
import { issueText } from "./model"
import { IntegrationContentProvider } from "../content"

const SessionStarter = lazy(() => import("#web/sessions/session-starter"))
export const ATTACHMENT_REFUSED = "Caudra started the session. The issue is too large to attach, so add a shorter excerpt to its chat."

export function IssueDetailPane({ connection, issueKey, repo, close, onBusyChange }: { connection: string; issueKey: string; repo?: string; close: () => void; onBusyChange: (busy: boolean) => void }) {
  const client = useApp(state => state.integrationsClient)
  const connected = useApp(state => state.integrations?.connections.find(item => item.id === connection))
  const capabilities = useApp(state => state.integrations?.integrations.find(item => item.id === connected?.integration)?.capabilities)
  const attach = useApp(state => state.addAttachments)
  const router = useRouter()
  const load = useCallback(() => client.issue(connection, issueKey, repo), [client, connection, issueKey, repo])
  const { data, error, refresh } = useIntegrationRead(load)
  const [creating, setCreating] = useState(false)
  const [busy, setBusy] = useState(false)
  const [attachmentError, setAttachmentError] = useState<Error | null>(null)
  return <section aria-label="Issue details" className="min-w-0 space-y-3">
    {error !== null && <IntegrationFailure error={error} onRetry={refresh} />}
    {!data && error === null && <p role="status">Loading issue…</p>}
    {attachmentError && <IntegrationFailure error={attachmentError} />}
    {data && <IntegrationContentProvider host={connected?.host ?? ""} repo={repo ?? ""} capabilities={capabilities}>
      <h2 className="text-lg font-semibold">{data.key}: {data.title}</h2>
      <div className="flex flex-wrap items-center gap-2"><Badge variant={data.done ? "secondary" : "outline"}>{data.state}</Badge>{data.kind && <span>{data.kind}</span>}<ExternalLink url={data.url}>Open on the web</ExternalLink></div>
      {creating ? <>
        <Button variant="ghost" disabled={busy} onClick={() => setCreating(false)}>Back to issue</Button>
        <Suspense fallback={<p role="status">Loading…</p>}><SessionStarter sends={false} onBusyChange={value => { setBusy(value); onBusyChange(value) }} complete={id => {
          const added = attach(id, [textAttachment(data.key, issueText(data))])
          void router.navigate({ to: "/sessions/$sessionId", params: { sessionId: id }, search: { panel: "chat" } })
          if (added) close()
          else { setCreating(false); setAttachmentError(new Error(ATTACHMENT_REFUSED)) }
        }} /></Suspense>
      </> : <>
        <div className="flex flex-wrap gap-2"><AddToSession source={{ kind: "integration", connection, ref: repo === undefined ? issueKey : `${repo}#${issueKey}` }} name={data.key} text={issueText(data)} onSent={close} /><Button onClick={() => setCreating(true)}>Start a session</Button></div>
        <IntegrationMarkdown text={data.body} />
        {data.comments_list.map(comment => <article key={comment.id} className="space-y-2 rounded border p-3">
          <header className="flex flex-wrap items-center gap-2"><PersonLabel person={comment.author} /><time dateTime={comment.created_at} className="text-xs text-muted-foreground">{new Date(comment.created_at).toLocaleString()}</time></header>
          <IntegrationMarkdown text={comment.body} />
        </article>)}
      </>}
    </IntegrationContentProvider>}
  </section>
}
