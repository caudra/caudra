import { byteLength, type Attachment } from "@/composer/draft"
import { randomId } from "@/lib/random-id"
import { connectionForHost } from "@/integrations/connection"
import type { Source } from "@/sessions/source"
import { useApp } from "@/store"
import { SendToSession } from "#web/sessions/send-to-session"
import { useSendTo } from "#web/sessions/use-send-to"
import type { Capabilities, ChangeRequestDetail, Check, RequestRef, Thread } from "@/integrations/schema"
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

type IntegrationSource = Extract<Source, { kind: "integration" }>

/** What a change request and its threads and checks add to a session: one source, keyed by the
 * connection that reads it as issues are, so they share the session chosen for any of them. */
function useRequestSource({ host, repo, number }: RequestRef): IntegrationSource {
  const connection = useApp(state => connectionForHost(state.integrations, host)?.id ?? host)
  return { kind: "integration", connection, ref: `${repo}#${number}` }
}

/** Adds `text` as a block named `name` to a session, `source` naming what it came from. */
export function AddToSession({ source, name, text, onSent }: { source: IntegrationSource; name: string; text: string; onSent?: () => void }) {
  const sendTo = useSendTo(source)
  return <SendToSession sendTo={sendTo} build={() => ({ attachments: [textAttachment(name, text)] })} onSent={onSent} />
}

/** {@link AddToSession} for change request `request`, or one of its threads or checks. */
export function AddRequestToSession({ request, name, text }: { request: RequestRef; name: string; text: string }) {
  return <AddToSession source={useRequestSource(request)} name={name} text={text} />
}
