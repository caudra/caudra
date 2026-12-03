import type { Attachment as ComposerAttachment } from "@/composer/draft"
import { byteLength } from "@/composer/draft"
import { randomId } from "@/lib/random-id"

import type { Attachment } from "./schema"

const SCHEME = "cgraph:"
const MIME = "text/plain"

/** The name a selection's chip shows. */
export function selectionName({ resource }: Attachment): string {
  const count = resource.objects.length + resource.links.length
  return `${resource.path.split("/").at(-1)} · ${count} ${count === 1 ? "record" : "records"}`
}

/** The URI the agent reads above a selection's text: the file and the bytes it was read from. */
export function selectionUri({ resource }: Attachment): string {
  return `${SCHEME}${encodeURIComponent(resource.path)}?sha256=${resource.sha256}`
}

/** A selection the engine rendered, as a composer chip: a text resource whose text the model reads
 * and whose `_meta` carries the typed resource, so every client sends the same block. */
export function graphAttachment(answer: Attachment): ComposerAttachment {
  return {
    id: randomId(),
    kind: "resource",
    name: selectionName(answer),
    size: byteLength(answer.text),
    block: {
      type: "resource",
      resource: { uri: selectionUri(answer), mimeType: MIME, text: answer.text },
      _meta: { caudra: { graph: answer.resource } },
    },
  }
}
