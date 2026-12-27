import { useState } from "react"

import type { NodeModels } from "@/headless/use-models"
import type { ClassReply, ModelClass } from "@/models/api"
import { listDraftOf, listNameOf, neededToList, type EndpointFields, type FormTarget, type ListState } from "@/models/form"

/** The models the server of an endpoint form's `fields` lists. `open` asks for them once per draft and `retry` asks
 * again. Each answer is kept under the draft that asked, so one for an older draft never shows for a newer one. The
 * drafts may hold a typed key, so they stay in this form's state. */
export function useEndpointModels(models: NodeModels, kind: ModelClass, reply: ClassReply, fields: EndpointFields, target: FormTarget) {
  const [asked, setAsked] = useState<Record<string, ListState>>({})
  const draft = listDraftOf(fields, target, kind, reply.presets)
  const key = JSON.stringify(draft)
  const list = asked[key]
  const record = (state: ListState) => setAsked((current) => ({ ...current, [key]: state }))
  const retry = async () => {
    const needed = neededToList(fields, target)
    if (needed !== null) {
      record({ state: "blocked", message: needed })
      return
    }
    record({ state: "asking" })
    record(await models.available(kind, listNameOf(target, reply.endpoints.map((endpoint) => endpoint.name)), draft))
  }
  const open = () => {
    if (list === undefined) void retry()
  }
  return { list, open, retry }
}
