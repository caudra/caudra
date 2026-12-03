import { useEffect, useState } from "react"
import { ShieldIcon } from "lucide-react"

import { CopyButton } from "#web/components/surfaces/copy-value"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Popover, PopoverBody, PopoverContent, PopoverDescription, PopoverHeader, PopoverTitle, PopoverTrigger } from "#web/components/ui/popover"
import type { BlockedRequest } from "@/browser/schema"
import { blockedLabel } from "./model"

export const BLOCKED_TITLE = "Requests the profile's filter lists blocked on this page. Click to list them."
export const BLOCKED_HEADING = "Blocked on this page"
export const BLOCKED_KEPT = "The latest 100, newest first, with the rule that blocked each."
export const BLOCKED_LOADING = "Loading…"
export const COPY_BLOCKED_URL = "Copy address"

/** The shield pill with the count of requests the shown page's filters blocked, which opens the
 * latest of them. `ask` asks the server for them again, as it does while the list is open and
 * the count grows. */
export function BlockedRequests({ count, requests, ask }: { count: number; requests: BlockedRequest[] | null; ask: () => void }) {
  const [open, setOpen] = useState(false)
  useEffect(() => {
    if (open) ask()
  }, [open, count, ask])
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger className="browser-button browser-owner" aria-label={blockedLabel(count)} title={BLOCKED_TITLE} data-testid="browser-blocked">
        <StatusPill size="sm" tone="muted" icon={ShieldIcon} label={blockedLabel(count)} />
      </PopoverTrigger>
      <PopoverContent align="end" className="w-96 max-w-[calc(100vw-1rem)]" showCloseButton data-testid="browser-blocked-list">
        <PopoverHeader>
          <PopoverTitle>{BLOCKED_HEADING}</PopoverTitle>
          <PopoverDescription className="text-xs">{BLOCKED_KEPT}</PopoverDescription>
        </PopoverHeader>
        <PopoverBody className="max-h-80">
          {requests === null ? (
            <p className="text-xs text-muted-foreground">{BLOCKED_LOADING}</p>
          ) : (
            <ul className="flex flex-col gap-1.5">
              {requests.toReversed().map((request, index) => (
                <li key={`${index}-${request.url}`} className="flex items-start gap-1.5" data-testid="browser-blocked-request">
                  <div className="min-w-0 flex-1">
                    <div className="truncate font-mono text-xs" title={request.url}>{request.url}</div>
                    <div className="truncate text-xs text-muted-foreground" title={request.reason}>
                      {request.resource} · {request.reason}
                    </div>
                  </div>
                  <CopyButton text={request.url} what="Address" label={COPY_BLOCKED_URL} />
                </li>
              ))}
            </ul>
          )}
        </PopoverBody>
      </PopoverContent>
    </Popover>
  )
}
