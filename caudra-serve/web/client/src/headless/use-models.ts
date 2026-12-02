import { useCallback, useEffect, useState } from "react"

import type { NodeId } from "@/lib/node"
import { MODELS_READ_OPERATION, type EndpointDraft, type ModelClass, type ModelsReply } from "@/models/api"
import { APPLIED, refusalOf, refusedPlainHttp, refusedStale, type TestState } from "@/models/form"
import { useApp } from "@/store"

/** A node's models as the page shows them: not read yet, not served by the node, unreadable, or read. */
export type ModelsView = { state: "loading" } | { state: "unsupported" } | { state: "failed"; message: string } | { state: "ready"; reply: ModelsReply }

/** How a save from the form ended: saved, or refused with why, whether the node wants consent to plain HTTP, and
 * whether the models changed after the revision the form opened with. */
export type SaveOutcome = { saved: true } | { saved: false; message: string; plainHttp: boolean; stale: boolean }

export const testKey = (kind: ModelClass, name: string) => `${kind}/${name}`

/** The decision and embedding models of `node`. Every write goes against the revision the page read, and the
 * list is read again after it, so the page never shows what it guessed. */
export function useNodeModels(node: NodeId) {
  const client = useApp((state) => state.modelsClient)
  const capabilities = useApp((state) => state.settingsClient)
  const [view, setView] = useState<ModelsView>({ state: "loading" })
  const [notice, setNotice] = useState<string | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [tests, setTests] = useState<Record<string, TestState>>({})
  const [generation, setGeneration] = useState(0)

  useEffect(() => {
    const cancel = new AbortController()
    const read = async (): Promise<ModelsView> => {
      const operations = await capabilities.operations(node, cancel.signal)
      if (!operations.includes(MODELS_READ_OPERATION)) return { state: "unsupported" }
      return { state: "ready", reply: await client.read(node, cancel.signal) }
    }
    read().then(
      (read) => { if (!cancel.signal.aborted) setView(read) },
      (error: unknown) => { if (!cancel.signal.aborted) setView({ state: "failed", message: refusalOf(error) }) },
    )
    return () => cancel.abort()
  }, [capabilities, client, node, generation])

  const reread = useCallback(() => setGeneration((current) => current + 1), [])
  /** Drops a test result that no longer describes the endpoint. */
  const forget = (kind: ModelClass, name: string) => setTests((current) => Object.fromEntries(Object.entries(current).filter(([key]) => key !== testKey(kind, name))))
  const revision = view.state === "ready" ? view.reply.revision : null

  /** Runs one write against `at`, the read revision unless a form pinned another, then reads the list again
   * whatever it answered. */
  const write = async (kind: ModelClass, change: (revision: string) => Promise<string>, at = revision): Promise<unknown> => {
    if (at === null) return null
    setBusy(true)
    setFailure(null)
    setNotice(null)
    try {
      await change(at)
      if (view.state === "ready") setNotice(APPLIED[view.reply[kind].applies])
      return null
    } catch (error) {
      return error
    } finally {
      setBusy(false)
      reread()
    }
  }

  const activate = async (kind: ModelClass, name: string | null) => {
    const error = await write(kind, (at) => client.activate(node, at, kind, name))
    if (error !== null) setFailure(refusalOf(error))
  }

  const remove = async (kind: ModelClass, name: string) => {
    const error = await write(kind, (at) => client.remove(node, at, kind, name))
    if (error !== null) setFailure(refusalOf(error))
    forget(kind, name)
  }

  /** Saves `draft` against `opened`, the revision its form opened with, so a retry never overwrites a change
   * the form has not shown. */
  const save = async (kind: ModelClass, name: string, draft: EndpointDraft, opened: string): Promise<SaveOutcome> => {
    const error = await write(kind, (at) => client.save(node, at, kind, name, draft), opened)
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

  const testSaved = async (kind: ModelClass, name: string) => {
    const key = testKey(kind, name)
    setTests((current) => ({ ...current, [key]: { state: "testing" } }))
    const tested = await test(kind, name)
    setTests((current) => ({ ...current, [key]: tested }))
  }

  return { view, revision, notice, failure, busy, tests, activate, remove, save, test, testSaved, reread }
}

export type NodeModels = ReturnType<typeof useNodeModels>
