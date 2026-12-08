import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { sentHeading } from "@/composer/draft"
import { graphAttachment } from "@/graph/chat"
import type { GraphClient } from "@/graph/client"
import type { GraphTarget, View } from "@/graph/schema"
import { SendToSession } from "#web/sessions/send-to-session"
import type { SendTo } from "#web/sessions/use-send-to"
import { notAtView, PREPARING, SEND_DESCRIPTION, SEND_TITLE } from "./graph-words"
import { useRead } from "./use-read"

type SendProps = {
  graph: GraphClient
  target: GraphTarget
  view: View
  scope: string
  ids: readonly string[]
  open: boolean
  close: () => void
  sendTo: SendTo
}

/** The selection as the engine renders it for chat, the exact text the model reads, and a button
 * that adds it to a session's message box as a chip. */
export function SendDialog({ graph, target, view, scope, ids, open, close, sendTo }: SendProps) {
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
        <SendToSession sendTo={sendTo} build={() => (attachment ? { attachments: [attachment] } : { refused: PREPARING })} onSent={close} disabled={!attachment} />
      </DialogFooter>
    </DialogContent>
  </Dialog>
}
