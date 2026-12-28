import { useCallback, useEffect, useRef, useState } from "react"

import type { NodeId } from "@/lib/node"
import type { AvailableImages, ImageModelsReply } from "@/models/api"
import { refusalOf } from "@/models/form"
import { useApp } from "@/store"

/** A node's image models as the page shows them: not read yet, unreadable, or read. */
export type ImageModelsView = { state: "loading" } | { state: "failed"; message: string } | { state: "ready"; reply: ImageModelsReply }

/** Where asking the signed-in services for the models they list stands. */
export type FoundImages = { state: "idle" } | { state: "asking" } | { state: "listed"; available: AvailableImages } | { state: "failed"; message: string }

/** The image model of `node`, read while `enabled`, which says the node serves it. */
export function useImageModels(node: NodeId, enabled: boolean) {
  const client = useApp((state) => state.modelsClient)
  const [view, setView] = useState<ImageModelsView>({ state: "loading" })
  const [found, setFound] = useState<FoundImages>({ state: "idle" })
  const [failure, setFailure] = useState<string | null>(null)
  const [generation, setGeneration] = useState(0)
  const writes = useRef(Promise.resolve())

  useEffect(() => {
    if (!enabled) return
    const cancel = new AbortController()
    client.readImages(node, cancel.signal).then(
      (reply) => { if (!cancel.signal.aborted) setView({ state: "ready", reply }) },
      (error: unknown) => { if (!cancel.signal.aborted) setView({ state: "failed", message: refusalOf(error) }) },
    )
    return () => cancel.abort()
  }, [client, node, enabled, generation])

  const reread = useCallback(() => {
    setFound({ state: "idle" })
    setFailure(null)
    setGeneration((current) => current + 1)
  }, [])

  /** Asks the services for their models, unless they answered since the last read. */
  const find = async () => {
    if (found.state === "asking" || found.state === "listed") return
    setFound({ state: "asking" })
    try {
      setFound({ state: "listed", available: await client.availableImages(node) })
    } catch (error) {
      setFound({ state: "failed", message: refusalOf(error) })
    }
  }

  /** Picks `model`, or the default when null, and shows what the node then uses. */
  const pick = (model: string | null) => {
    writes.current = writes.current.then(async () => {
      setFailure(null)
      try {
        setView({ state: "ready", reply: await client.pickImage(node, model) })
      } catch (error) {
        setFailure(refusalOf(error))
      }
    })
    return writes.current
  }

  return { view, found, failure, find, pick, reread }
}

export type NodeImageModels = ReturnType<typeof useImageModels>
