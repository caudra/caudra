import { useState } from "react"

import type { McpResources } from "@/acp/mcp"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle
} from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { MCP_CONNECTING, mcpTarget, resourceSuggestions, type McpTarget } from "#web/mcp/resources"

export default function McpPicker({
  open,
  onOpenChange,
  listing,
  pick,
  onCloseAutoFocus
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  listing: McpResources | null
  pick: (target: McpTarget) => void
  onCloseAutoFocus: (event: Event) => void
}) {
  const [query, setQuery] = useState("")
  const suggestions = resourceSuggestions(listing, query)
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        onCloseAutoFocus={onCloseAutoFocus}
        className="grid max-h-[85dvh] grid-rows-[auto_auto_minmax(0,1fr)]"
        data-testid="mcp-picker"
      >
        <DialogHeader>
          <DialogTitle>Attach an MCP resource</DialogTitle>
          <DialogDescription>
            Reads the resource now and attaches what it holds to your next message.
          </DialogDescription>
        </DialogHeader>
        <Input
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          placeholder="Filter resources"
          aria-label="Filter resources"
        />
        <div className="min-h-0 overflow-y-auto">
          {listing?.connecting && (
            <p className="py-2 text-xs text-muted-foreground" role="status">
              {MCP_CONNECTING}
            </p>
          )}
          {listing === null ? (
            <p className="py-2 text-sm text-muted-foreground" role="status">
              Loading resources…
            </p>
          ) : suggestions.length === 0 ? (
            <p className="py-2 text-sm text-muted-foreground">
              {query ? "No resources match." : "This session's MCP servers offer no resources."}
            </p>
          ) : (
            <ul aria-label="MCP resources">
              {suggestions.map((suggestion, index) => (
                <li key={suggestion.id}>
                  {suggestion.group !== suggestions[index - 1]?.group && (
                    <p className="pt-2 pb-1 text-xs font-medium text-muted-foreground">
                      {suggestion.group}
                    </p>
                  )}
                  <button
                    type="button"
                    className="flex min-h-11 w-full flex-col rounded-md px-2 py-1 text-left hover:bg-accent hover:text-accent-foreground"
                    onClick={() => {
                      const target = mcpTarget(suggestion)
                      if (target) pick(target)
                      onOpenChange(false)
                    }}
                  >
                    <span className="w-full truncate text-sm">{suggestion.label}</span>
                    <span className="w-full truncate text-xs text-muted-foreground">
                      {suggestion.detail}
                    </span>
                  </button>
                </li>
              ))}
            </ul>
          )}
        </div>
      </DialogContent>
    </Dialog>
  )
}
