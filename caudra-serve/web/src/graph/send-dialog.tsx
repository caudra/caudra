import { MessageSquarePlusIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { sentHeading } from "@/composer/draft"
import { graphAttachment } from "@/graph/chat"
import type { GraphClient } from "@/graph/client"
import type { GraphTarget, View } from "@/graph/schema"
import { ADD_TO_CHAT, notAtView, PREPARING, SEND_DESCRIPTION, SEND_TITLE } from "./graph-words"
import { useRead } from "./use-read"

type SendProps = {
  graph: GraphClient
  target: GraphTarget
  view: View
  scope: string
  ids: readonly string[]
  open: boolean
  close: () => void
  /** Adds the chip to the chat's message box, answering whether it could. */
  add: (attachment: ReturnType<typeof graphAttachment>) => boolean
}

/** The selection as the engine renders it for chat, the exact text the model reads, and a button
 * that adds it to the message box as a chip. */
export function SendDialog({ graph, target, view, scope, ids, open, close, add }: SendProps) {
  const read = useRead(open ? JSON.stringify([scope, ids]) : null, signal => graph.attachment(target, [...ids], view, { signal }))
  const attachment = read.kind === "ready" ? graphAttachment(read.data) : null
  const sent = attachment && `${sentHeading(attachment) ?? ""}\n${read.kind === "ready" ? read.data.text : ""}`
  return <Dialog open={open} onOpenChange={next => { if (!next) close() }}>
    <DialogContent className="sm:max-w-2xl" data-testid="graph-send">
      <DialogHeader>
        <DialogTitle>{SEND_TITLE}</DialogTitle>
        <DialogDescription>{SEND_DESCRIPTION}</DialogDescription>
      </DialogHeader>
      <DialogBody className="min-h-0 overflow-y-auto">
        {read.kind === "loading" && <p role="status" className="text-muted-foreground">{PREPARING}</p>}
        {read.kind === "failed" && <p role="alert" className="text-destructive">{read.error}</p>}
        {read.kind === "ready" && read.data.resource.missing.length > 0 && <p className="mb-2 text-xs text-muted-foreground">{notAtView(read.data.resource.missing)}</p>}
        {sent && <pre className="max-h-96 overflow-auto rounded-md border bg-muted p-2 font-mono text-xs whitespace-pre-wrap break-words" data-testid="graph-send-text">{sent}</pre>}
      </DialogBody>
      <DialogFooter>
        <Button disabled={!attachment} className="pointer-coarse:min-h-11" onClick={() => { if (attachment && add(attachment)) close() }}><MessageSquarePlusIcon />{ADD_TO_CHAT}</Button>
      </DialogFooter>
    </DialogContent>
  </Dialog>
}
