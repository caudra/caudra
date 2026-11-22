import { useContext, useEffect, type ReactNode } from "react"
import { RotateCwIcon } from "lucide-react"
import { linkable } from "@/chat/markdown-blocks"
import { MarkdownPreviewBody } from "#web/media/markdown-preview"
import { ShellContext } from "#web/components/shell"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { useApp } from "@/store"
import { SignedOut } from "@/store/shell"
import { IntegrationError, type Person } from "@/integrations/schema"

export const RETRY = "Retry"

export function RetryButton({ onRetry, disabled }: { onRetry: () => void; disabled?: boolean }) {
  return <Button variant="outline" size="xs" className="pointer-coarse:min-h-11" disabled={disabled} onClick={onRetry}><RotateCwIcon />{RETRY}</Button>
}

/** A failed integration call as a danger notice, with a retry when `onRetry` can try again. */
export function IntegrationFailure({ error, onRetry }: { error: unknown; onRetry?: () => void }) {
  const shell = useContext(ShellContext)
  const refresh = useApp((state) => state.refresh)
  const signedOut = error instanceof SignedOut
  useEffect(() => { if (signedOut) void refresh() }, [error, signedOut, refresh])
  if (signedOut) return null
  return <Notice tone="danger" role="alert" action={onRetry && <RetryButton onRetry={onRetry} />}>
    <p>
      {error instanceof Error ? error.message : String(error)}
      {error instanceof IntegrationError && error.reason === "rate_limited" && error.retry_at && <> Retry after <time dateTime={error.retry_at}>{new Date(error.retry_at).toLocaleString()}</time>.</>}
      {error instanceof IntegrationError && error.reason === "not_connected" && shell && <Button variant="link" size="xs" className="h-auto p-0 pl-1 pointer-coarse:min-h-11" onClick={shell.openIntegrations}>Open Integrations</Button>}
    </p>
  </Notice>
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
  return <MarkdownPreviewBody text={text} onTaskToggle={onTaskToggle} />
}
