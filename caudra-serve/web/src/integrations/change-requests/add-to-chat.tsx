import { Button } from "#web/components/ui/button"
import { byteLength, type Attachment } from "@/composer/draft"
import { randomId } from "@/lib/random-id"
import { usePanel } from "#web/router"
import { useAddToChat } from "#web/workbench/open"
import type { Capabilities, ChangeRequestDetail, Check, Thread } from "@/integrations/schema"
import { requestNames } from "./naming"

export function requestText(request: ChangeRequestDetail, capabilities?: Capabilities): string {
  const { noun, sigil } = requestNames(capabilities)
  return `${noun.charAt(0).toUpperCase()}${noun.slice(1)} ${sigil}${request.number}: ${request.title}\n${request.url}\nBranch: ${request.head_ref} into ${request.base_ref}\nState: ${request.state}${request.draft ? " (draft)" : ""}\n\n${request.body}`
}

export function threadText(thread: Thread, url: string): string {
  return `Review thread: ${thread.path}:${thread.line ?? "unknown"} (${thread.side} side)\n${url}\n${thread.resolved ? "Resolved" : "Unresolved"}${thread.outdated ? ", outdated" : ""}\n\n${thread.comments.map(comment => `${comment.author?.login ?? "Unknown author"}:\n${comment.body}`).join("\n\n")}`
}

export function checkText(check: Check): string {
  return `Check: ${check.name}\nConclusion: ${check.conclusion ?? check.status}\n${check.url ?? ""}\n\n${check.summary ?? ""}`
}

export function textAttachment(name: string, text: string): Attachment {
  return { kind: "text", id: randomId(), name, text, size: byteLength(text) }
}

export const OPEN_A_SESSION = "Open a session to add this to chat."

export function AddToChat({ name, text, onAdded }: { name: string; text: string; onAdded?: () => void }) {
  const add = useAddToChat()
  const { sessionId } = usePanel()
  return <Button variant="outline" disabled={!sessionId} title={sessionId ? undefined : OPEN_A_SESSION} onClick={() => { if (add(textAttachment(name, text))) onAdded?.() }}>Add to chat</Button>
}
