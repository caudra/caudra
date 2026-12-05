import { useCallback, useEffect, useRef, useState } from "react"

import type { HubSet } from "@/headless/use-hub-assignments"
import type { NodeId } from "@/lib/node"
import { MCP_AUTH_OPERATION, MCP_READ_OPERATION, MCP_WRITE_OPERATION, type Begun, type FleetMcpServer, type McpDraft, type McpReply, type Written } from "@/mcp-servers/api"
import { endsSignIn, refusalOf, refusedKeptSignIn, refusedPlainHttp, refusedStale, refusedUnknown } from "@/mcp-servers/form"
import { cleanupSkipped, reconnectedText, removedText, savedText, signedInText, signedOutText, turnedText } from "@/mcp-servers/text"
import { useApp } from "@/store"

/** A node's MCP servers as the page shows them: not read yet, not served by the node, unreadable, or read, with
 * whether the node lets this page change them and sign in to them. */
export type McpView =
  | { state: "loading" }
  | { state: "unsupported" }
  | { state: "failed"; message: string }
  | { state: "ready"; reply: McpReply; canWrite: boolean; canAuth: boolean }

/** How a save from the form ended: saved, or refused with why, whether the node wants consent to plain HTTP, and
 * whether the servers changed after the revision the form opened with. */
export type SaveOutcome = { saved: true } | { saved: false; message: string; plainHttp: boolean; stale: boolean }

/** The MCP servers of `node`. Every write goes against the revision the page read, the page says which running
 * sessions it reached, and the list is read again after it, so the page never shows what it guessed. `onChanged`
 * runs after each write and sign-in too, for a page that shows more of what the change touched. */
export function useNodeMcp(node: NodeId, onChanged?: () => void) {
  const client = useApp((state) => state.mcpClient)
  const capabilities = useApp((state) => state.settingsClient)
  const [view, setView] = useState<McpView>({ state: "loading" })
  const [notice, setNotice] = useState<string | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [generation, setGeneration] = useState(0)
  const [cleanup, setCleanup] = useState<string | null>(null)

  const load = useCallback(async (signal?: AbortSignal): Promise<McpView> => {
    try {
      const operations = await capabilities.operations(node, signal)
      if (!operations.includes(MCP_READ_OPERATION)) return { state: "unsupported" }
      const reply = await client.read(node, signal)
      return { state: "ready", reply, canWrite: operations.includes(MCP_WRITE_OPERATION), canAuth: operations.includes(MCP_AUTH_OPERATION) }
    } catch (error) {
      return { state: "failed", message: refusalOf(error) }
    }
  }, [capabilities, client, node])

  useEffect(() => {
    const cancel = new AbortController()
    void load(cancel.signal).then((read) => { if (!cancel.signal.aborted) setView(read) })
    return () => cancel.abort()
  }, [load, generation])

  const reread = useCallback(() => {
    setGeneration((current) => current + 1)
    onChanged?.()
  }, [onChanged])
  const revision = view.state === "ready" ? view.reply.revision : null

  /** Reads the list now and shows it, answering what the read found, or null when it failed. */
  const refresh = async (): Promise<McpReply | null> => {
    const read = await load()
    setView(read)
    return read.state === "ready" ? read.reply : null
  }

  /** Runs one change, says what it reached once it lands, then reads the list again whatever it answered. */
  const run = async (change: () => Promise<Written>, said: (written: Written) => string): Promise<unknown> => {
    setBusy(true)
    setFailure(null)
    setNotice(null)
    try {
      setNotice(said(await change()))
      return null
    } catch (error) {
      return error
    } finally {
      setBusy(false)
      reread()
    }
  }

  const act = async (change: () => Promise<Written>, said: (written: Written) => string) => {
    const error = await run(change, said)
    if (error !== null) setFailure(refusalOf(error))
  }

  const toggle = (name: string, enabled: boolean) => revision === null ? Promise.resolve() : act(() => client.toggle(node, revision, name, enabled), (written) => turnedText(name, enabled, written))
  /** Turns `name` on or off as `toggle` does, answering how that ended for a dialog to say instead of the page. */
  const setEnabled = async (name: string, enabled: boolean): Promise<HubSet> => {
    if (revision === null) return { outcome: "stale" }
    try {
      await client.toggle(node, revision, name, enabled)
      return { outcome: "done" }
    } catch (error) {
      return refusedStale(error) ? { outcome: "stale" } : { outcome: "refused", reason: refusalOf(error) }
    } finally {
      reread()
    }
  }
  /** Removes `name`. When the node removes it from the file but keeps its sign-in, the page offers to finish that. */
  const remove = async (name: string) => {
    if (revision === null) return
    const error = await run(() => client.remove(node, revision, name), (written) => removedText(name, written))
    if (error === null) return
    if (refusedKeptSignIn(error)) setCleanup(name)
    else setFailure(refusalOf(error))
  }

  /** Signs out the server whose removal kept its sign-in, against a list read now, and only while that list holds
   * no server by its name: a server added again under the name keeps its sign-in. */
  const finishCleanup = async () => {
    if (cleanup === null) return
    setBusy(true)
    setFailure(null)
    setNotice(null)
    try {
      const latest = await refresh()
      if (latest === null) return
      if (latest.servers.some((server) => server.name === cleanup)) {
        setCleanup(null)
        setNotice(cleanupSkipped(cleanup))
        return
      }
      const written = await client.remove(node, latest.revision, cleanup)
      setCleanup(null)
      setNotice(signedOutText(cleanup, written))
    } catch (error) {
      if (refusedUnknown(error)) setCleanup(null)
      else setFailure(refusalOf(error))
    } finally {
      setBusy(false)
      reread()
    }
  }
  const reconnect = (name: string) => act(() => client.reconnect(node, name), (written) => reconnectedText(name, written))
  const signOut = (name: string) => act(() => client.signOut(node, name), (written) => signedOutText(name, written))

  /** Saves `draft` against `opened`, the revision its form opened with, so a retry never overwrites a change the
   * form has not shown. */
  const save = async (name: string, draft: McpDraft, opened: string): Promise<SaveOutcome> => {
    const error = await run(() => client.save(node, opened, name, draft), (written) => savedText(name, written))
    if (error === null) return { saved: true }
    return { saved: false, message: refusalOf(error), plainHttp: refusedPlainHttp(error), stale: refusedStale(error) }
  }

  /** Says what a sign-in that finished elsewhere reached, and reads the list again. */
  const signedIn = (name: string, written: Written) => {
    setFailure(null)
    setNotice(signedInText(name, written))
    reread()
  }

  const canWrite = view.state === "ready" && view.canWrite
  const canAuth = view.state === "ready" && view.canAuth
  return { view, revision, canWrite, canAuth, notice, failure, busy, cleanup, toggle, setEnabled, remove, finishCleanup, reconnect, signOut, save, signedIn, refresh }
}

export type NodeMcp = ReturnType<typeof useNodeMcp>

/** The hub's own MCP servers across the fleet, read again with `reload`. The last list read stays while a read fails. */
export function useFleetMcp() {
  const client = useApp((state) => state.mcpClient)
  const [servers, setServers] = useState<FleetMcpServer[] | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [generation, setGeneration] = useState(0)
  useEffect(() => {
    const cancel = new AbortController()
    client.fleet(cancel.signal).then(
      (read) => { if (!cancel.signal.aborted) { setServers(read); setFailure(null) } },
      (error: unknown) => { if (!cancel.signal.aborted) setFailure(refusalOf(error)) },
    )
    return () => cancel.abort()
  }, [client, generation])
  const reload = useCallback(() => setGeneration((current) => current + 1), [])
  return { servers, failure, reload }
}

/** The sign-in the dialog shows: the server, and the flow the node began for it, or null once a refusal ended that
 * flow and only a new one can sign in. */
export interface Signing {
  name: string
  begun: Begun | null
}

/** A sign-in to one of `node`'s servers by pasting the address the browser lands on. `start` begins it on the node,
 * which answers the page to open, and `finish` sends the pasted address, which this keeps nowhere else. One sign-in
 * runs at a time, and an answer for one the dialog no longer shows changes nothing in it. */
export function useMcpSignIn(node: NodeId, onSigned: (name: string, written: Written) => void) {
  const client = useApp((state) => state.mcpClient)
  const attempt = useRef(0)
  const [signing, setSigning] = useState<Signing | null>(null)
  const [beginning, setBeginning] = useState(false)
  const [failure, setFailure] = useState<string | null>(null)
  const [finishFailure, setFinishFailure] = useState<string | null>(null)
  const [finishing, setFinishing] = useState(false)

  /** Begins a sign-in to `name`, in the open dialog when it starts one again. */
  const start = async (name: string) => {
    if (beginning || finishing) return
    const current = ++attempt.current
    const again = signing !== null
    setBeginning(true)
    setFailure(null)
    setFinishFailure(null)
    try {
      const begun = await client.beginSignIn(node, name)
      if (current === attempt.current) setSigning({ name, begun })
    } catch (error) {
      if (current !== attempt.current) return
      if (again) setFinishFailure(refusalOf(error))
      else setFailure(refusalOf(error))
    } finally {
      setBeginning(false)
    }
  }

  const finish = async (pasted: string) => {
    if (!signing?.begun || finishing) return
    const current = attempt.current
    const { name, begun } = signing
    setFinishing(true)
    setFinishFailure(null)
    try {
      const written = await client.finishSignIn(node, name, begun.flow, pasted.trim())
      if (current === attempt.current) setSigning(null)
      onSigned(name, written)
    } catch (error) {
      if (current !== attempt.current) return
      if (endsSignIn(error)) setSigning({ name, begun: null })
      setFinishFailure(refusalOf(error))
    } finally {
      setFinishing(false)
    }
  }

  const close = () => {
    attempt.current += 1
    setSigning(null)
    setFinishFailure(null)
  }

  const busy = beginning || signing !== null
  return { signing, beginning, busy, failure, finishFailure, finishing, start, finish, close }
}

export type McpSignIn = ReturnType<typeof useMcpSignIn>
