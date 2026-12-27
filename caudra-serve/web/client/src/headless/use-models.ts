import { useCallback, useEffect, useState } from "react"

import type { NodeId } from "@/lib/node"
import { IMAGE_MODELS_READ_OPERATION, IMAGE_MODELS_WRITE_OPERATION, MODEL_CLASSES, MODELS_AVAILABLE_OPERATION, MODELS_READ_OPERATION, MODELS_TEST_OPERATION, MODELS_WRITE_OPERATION, type Choice, type EndpointDraft, type ModelClass, type ModelsReply } from "@/models/api"
import { changedNotice, inUse, isChosen, NOW_IN_USE, refusalOf, refusedPlainHttp, refusedStale, REMOVED, RENAMED, SAVED, TURNED_OFF, usableLent, type ListState, type TestState } from "@/models/form"
import { useApp } from "@/store"

/** A node's models as the page shows them: not read yet, not served by the node, unreadable, or read, with
 * what the node lets this page do with them. */
export type ModelsView =
  | { state: "loading" }
  | { state: "unsupported" }
  | { state: "failed"; message: string }
  | { state: "ready"; reply: ModelsReply; canWrite: boolean; canTest: boolean; canList: boolean; canReadImages: boolean; canPickImages: boolean }

/** How a save from the form ended: saved, or refused with why, whether the node wants consent to plain HTTP, and
 * whether the models changed after the revision the form opened with. */
export type SaveOutcome = { saved: true } | { saved: false; message: string; plainHttp: boolean; stale: boolean }

export const testKey = (kind: ModelClass, name: string) => `${kind}/${name}`
/** How often, and how many times, the page reads the list again while the node takes up what the hub lends. */
export const LENT_POLL_MS = 500
export const LENT_POLL_TRIES = 10

/** The hub's endpoints `reply` lists, each as `class/name`. */
const listedLent = (reply: ModelsReply) => MODEL_CLASSES.flatMap((kind) => reply[kind].endpoints.filter((endpoint) => endpoint.source === "hub").map((endpoint) => testKey(kind, endpoint.name)))

/** Whether the hub's endpoints `reply` lists are exactly `lent`, each as `class/name`. */
const lists = (reply: ModelsReply, lent: ReadonlySet<string>) => {
  const listed = listedLent(reply)
  return listed.length === lent.size && listed.every((key) => lent.has(key))
}

/** A model the hub began to lend from this page while the node used another of its class. */
export interface SwitchOffer {
  kind: ModelClass
  name: string
  current: string
}

/** The decision and embedding models of `node`. Every write goes against the revision the page read, and the
 * list is read again after it, so the page never shows what it guessed. */
export function useNodeModels(node: NodeId, pollMs = LENT_POLL_MS) {
  const client = useApp((state) => state.modelsClient)
  const capabilities = useApp((state) => state.settingsClient)
  const [view, setView] = useState<ModelsView>({ state: "loading" })
  const [notice, setNotice] = useState<string | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [tests, setTests] = useState<Record<string, TestState>>({})
  const [generation, setGeneration] = useState(0)
  const [awaited, setAwaited] = useState<{ lent: ReadonlySet<string>; before: ReadonlySet<string>; tries: number } | null>(null)
  const [fresh, setFresh] = useState<ReadonlySet<string>>(new Set())

  useEffect(() => {
    const cancel = new AbortController()
    const read = async (): Promise<ModelsView> => {
      const operations = await capabilities.operations(node, cancel.signal)
      if (!operations.includes(MODELS_READ_OPERATION)) return { state: "unsupported" }
      const reply = await client.read(node, cancel.signal)
      return {
        state: "ready",
        reply,
        canWrite: operations.includes(MODELS_WRITE_OPERATION),
        canTest: operations.includes(MODELS_TEST_OPERATION),
        canList: operations.includes(MODELS_AVAILABLE_OPERATION),
        canReadImages: operations.includes(IMAGE_MODELS_READ_OPERATION),
        canPickImages: operations.includes(IMAGE_MODELS_WRITE_OPERATION),
      }
    }
    read().then(
      (read) => { if (!cancel.signal.aborted) setView(read) },
      (error: unknown) => { if (!cancel.signal.aborted) setView({ state: "failed", message: refusalOf(error) }) },
    )
    return () => cancel.abort()
  }, [capabilities, client, node, generation])

  const reread = useCallback(() => setGeneration((current) => current + 1), [])

  useEffect(() => {
    if (awaited === null || view.state !== "ready") return
    if (lists(view.reply, awaited.lent) || awaited.tries >= LENT_POLL_TRIES) {
      setFresh(new Set([...awaited.lent].filter((key) => !awaited.before.has(key))))
      setAwaited(null)
      return
    }
    const timer = setTimeout(() => {
      setAwaited({ ...awaited, tries: awaited.tries + 1 })
      reread()
    }, pollMs)
    return () => clearTimeout(timer)
  }, [awaited, view, pollMs, reread])

  /** Reads the list again until it holds just `lent`, the hub's endpoints as `class/name`, or a few reads pass. */
  const awaitLent = useCallback((lent: ReadonlySet<string>) => {
    setAwaited({ lent, before: new Set(view.state === "ready" ? listedLent(view.reply) : []), tries: 0 })
    reread()
  }, [reread, view])
  /** Drops the offer to switch to `name`. */
  const dismiss = (kind: ModelClass, name: string) => setFresh((current) => new Set([...current].filter((key) => key !== testKey(kind, name))))
  /** The models the hub began to lend from this page that the node lists and could use in place of the one it
   * uses now. */
  const switchOffers: SwitchOffer[] = view.state !== "ready" ? [] : MODEL_CLASSES.flatMap((kind) => {
    const reply = view.reply[kind]
    const current = inUse(reply)
    if (current === null) return []
    return reply.endpoints
      .filter((endpoint) => fresh.has(testKey(kind, endpoint.name)) && usableLent(endpoint) && !isChosen(reply, endpoint))
      .map((endpoint) => ({ kind, name: endpoint.name, current }))
  })
  /** Drops a test result that no longer describes the endpoint. */
  const forget = (kind: ModelClass, name: string) => setTests((current) => Object.fromEntries(Object.entries(current).filter(([key]) => key !== testKey(kind, name))))
  const revision = view.state === "ready" ? view.reply.revision : null

  /** Runs one write against `at`, the read revision unless a form pinned another, says what `changed` once it
   * lands, then reads the list again whatever it answered. */
  const write = async (kind: ModelClass, changed: string, change: (revision: string) => Promise<string>, at = revision): Promise<unknown> => {
    if (at === null) return null
    setBusy(true)
    setFailure(null)
    setNotice(null)
    try {
      await change(at)
      if (view.state === "ready") setNotice(changedNotice(changed, view.reply[kind].applies))
      return null
    } catch (error) {
      return error
    } finally {
      setBusy(false)
      reread()
    }
  }

  const activate = async (kind: ModelClass, choice: Choice | null) => {
    const error = await write(kind, choice === null ? TURNED_OFF : NOW_IN_USE, (at) => client.activate(node, at, kind, choice))
    if (error !== null) setFailure(refusalOf(error))
  }

  const remove = async (kind: ModelClass, name: string) => {
    const error = await write(kind, REMOVED, (at) => client.remove(node, at, kind, name))
    if (error !== null) setFailure(refusalOf(error))
    forget(kind, name)
  }

  /** Renames the node's own `from` to `to`, answering why the node refused, or null once it is renamed. */
  const rename = async (kind: ModelClass, from: string, to: string): Promise<string | null> => {
    const error = await write(kind, RENAMED, (at) => client.rename(node, at, kind, from, to))
    if (error !== null) return refusalOf(error)
    forget(kind, from)
    return null
  }

  /** Saves `draft` against `opened`, the revision its form opened with, so a retry never overwrites a change
   * the form has not shown. */
  const save = async (kind: ModelClass, name: string, draft: EndpointDraft, opened: string): Promise<SaveOutcome> => {
    const error = await write(kind, SAVED, (at) => client.save(node, at, kind, name, draft), opened)
    if (error === null) {
      forget(kind, name)
      return { saved: true }
    }
    return { saved: false, message: refusalOf(error), plainHttp: refusedPlainHttp(error), stale: refusedStale(error) }
  }

  /** Tests `name` as saved, or `draft` under that name, which the form shows without the page. */
  const test = async (kind: ModelClass, name: string, draft?: EndpointDraft): Promise<TestState> => {
    try {
      return { state: "done", tested: await client.test(node, kind, name, draft) }
    } catch (error) {
      return { state: "refused", message: refusalOf(error) }
    }
  }

  /** Asks the server of `draft` for its models, under `name`. */
  const available = async (kind: ModelClass, name: string, draft: EndpointDraft): Promise<ListState> => {
    try {
      const answer = await client.available(node, kind, name, draft)
      return answer.outcome === "listed" ? { state: "listed", models: answer.models } : { state: "failed", message: answer.reason }
    } catch (error) {
      return { state: "failed", message: refusalOf(error) }
    }
  }

  const testSaved = async (kind: ModelClass, name: string) => {
    const key = testKey(kind, name)
    setTests((current) => ({ ...current, [key]: { state: "testing" } }))
    const tested = await test(kind, name)
    setTests((current) => ({ ...current, [key]: tested }))
  }

  const canWrite = view.state === "ready" && view.canWrite
  const canTest = view.state === "ready" && view.canTest
  const canList = view.state === "ready" && view.canList
  const canReadImages = view.state === "ready" && view.canReadImages
  const canPickImages = view.state === "ready" && view.canPickImages
  return { view, revision, canWrite, canTest, canList, canReadImages, canPickImages, notice, failure, busy, tests, activate, remove, rename, save, test, testSaved, available, reread, awaitLent, switchOffers, dismiss }
}

export type NodeModels = ReturnType<typeof useNodeModels>
