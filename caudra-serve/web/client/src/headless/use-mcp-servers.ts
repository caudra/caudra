import { useCallback, useEffect, useState } from "react"

import type { NodeId } from "@/lib/node"
import { MCP_AUTH_OPERATION, MCP_READ_OPERATION, MCP_WRITE_OPERATION, type Begun, type FleetMcpServer, type McpDraft, type McpReply, type Written } from "@/mcp-servers/api"
import { refusalOf, refusedPlainHttp, refusedStale } from "@/mcp-servers/form"
import { reconnectedText, removedText, savedText, signedInText, signedOutText, turnedText } from "@/mcp-servers/text"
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
 * sessions it reached, and the list is read again after it, so the page never shows what it guessed. */
export function useNodeMcp(node: NodeId) {
  const client = useApp((state) => state.mcpClient)
  const capabilities = useApp((state) => state.settingsClient)
  const [view, setView] = useState<McpView>({ state: "loading" })
  const [notice, setNotice] = useState<string | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [generation, setGeneration] = useState(0)

  useEffect(() => {
    const cancel = new AbortController()
    const read = async (): Promise<McpView> => {
      const operations = await capabilities.operations(node, cancel.signal)
      if (!operations.includes(MCP_READ_OPERATION)) return { state: "unsupported" }
      const reply = await client.read(node, cancel.signal)
      return { state: "ready", reply, canWrite: operations.includes(MCP_WRITE_OPERATION), canAuth: operations.includes(MCP_AUTH_OPERATION) }
    }
    read().then(
      (read) => { if (!cancel.signal.aborted) setView(read) },
      (error: unknown) => { if (!cancel.signal.aborted) setView({ state: "failed", message: refusalOf(error) }) },
    )
    return () => cancel.abort()
  }, [capabilities, client, node, generation])

  const reread = useCallback(() => setGeneration((current) => current + 1), [])
  const revision = view.state === "ready" ? view.reply.revision : null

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
  const remove = (name: string) => revision === null ? Promise.resolve() : act(() => client.remove(node, revision, name), (written) => removedText(name, written))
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
  return { view, revision, canWrite, canAuth, notice, failure, busy, toggle, remove, reconnect, signOut, save, signedIn, reread }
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

/** A sign-in to one of `node`'s servers by pasting the address the browser lands on. `start` begins it on the node,
 * which answers the page to open, and `finish` sends the pasted address, which this keeps nowhere else. */
export function useMcpSignIn(node: NodeId, onSigned: (name: string, written: Written) => void) {
  const client = useApp((state) => state.mcpClient)
  const [signing, setSigning] = useState<{ name: string; begun: Begun } | null>(null)
  const [beginning, setBeginning] = useState<string | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [finishFailure, setFinishFailure] = useState<string | null>(null)
  const [finishing, setFinishing] = useState(false)

  const start = async (name: string) => {
    setBeginning(name)
    setFailure(null)
    setFinishFailure(null)
    try {
      setSigning({ name, begun: await client.beginSignIn(node, name) })
    } catch (error) {
      setFailure(refusalOf(error))
    } finally {
      setBeginning(null)
    }
  }

  const finish = async (pasted: string) => {
    if (signing === null) return
    setFinishing(true)
    setFinishFailure(null)
    try {
      const written = await client.finishSignIn(node, signing.name, signing.begun.flow, pasted.trim())
      setSigning(null)
      onSigned(signing.name, written)
    } catch (error) {
      setFinishFailure(refusalOf(error))
    } finally {
      setFinishing(false)
    }
  }

  const close = () => {
    setSigning(null)
    setFinishFailure(null)
  }

  return { signing, beginning, failure, finishFailure, finishing, start, finish, close }
}

export type McpSignIn = ReturnType<typeof useMcpSignIn>
