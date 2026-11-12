import { useContext, useEffect, type ReactNode } from "react"
import { linkable, LocalImages, Markdown } from "@/chat/markdown"
import { ShellContext } from "@/components/shell"
import { Button } from "@/components/ui/button"
import { useApp } from "@/store"
import { SignedOut } from "@/store/shell"
import { IntegrationError, type Person } from "./schema"

export function IntegrationFailure({ error }: { error: unknown }) {
  const shell = useContext(ShellContext)
  const refresh = useApp((state) => state.refresh)
  const signedOut = error instanceof SignedOut
  useEffect(() => { if (signedOut) void refresh() }, [error, signedOut, refresh])
  if (signedOut) return null
  return <div role="alert" className="text-sm text-destructive">
    {error instanceof Error ? error.message : String(error)}
    {error instanceof IntegrationError && error.reason === "rate_limited" && error.retry_at && <> Retry after <time dateTime={error.retry_at}>{new Date(error.retry_at).toLocaleString()}</time>.</>}
    {error instanceof IntegrationError && error.reason === "not_connected" && shell && <Button variant="link" onClick={shell.openIntegrations}>Open Integrations</Button>}
  </div>
}

export function ExternalLink({ url, children }: { url: string | null; children: ReactNode }) {
  const href = linkable(url)
  return href ? <a href={href} target="_blank" rel="noreferrer" className="inline-flex items-center text-primary underline underline-offset-2 pointer-coarse:min-h-11">{children}</a> : <span>{children}</span>
}

export function PersonLabel({ person }: { person: Person | null }) {
  const login = person?.login ?? "Unknown author"
  return <span className="inline-flex items-center gap-2"><span aria-hidden className="flex size-6 shrink-0 items-center justify-center rounded-full bg-muted text-xs uppercase">{login.slice(0, 2)}</span>{login}</span>
}

export function IntegrationMarkdown({ text, onTaskToggle }: { text: string; onTaskToggle?: (offset: number) => void }) {
  return <LocalImages.Provider value={false}><Markdown text={text} density="document" html onTaskToggle={onTaskToggle} /></LocalImages.Provider>
}
