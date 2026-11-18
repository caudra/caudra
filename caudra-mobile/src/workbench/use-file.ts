import { useEffect, useMemo, useRef, useState } from "react"

import { errorMessage } from "@/lib/error-message"
import { workbenchClient } from "@/workbench/client"
import type { FilePlace } from "~/navigation/routes"
import type { ServerConnection } from "~/servers/connection"

export type FileState =
  | { kind: "loading" }
  | { kind: "failed"; message: string }
  | { kind: "binary" }
  | { kind: "text"; contents: string }

const LOADING: FileState = { kind: "loading" }
const BINARY: FileState = { kind: "binary" }
/** `connection.request` signs every request itself. */
const NO_TOKEN = () => null

/**
 * One worktree file through the server's workbench API: its text once read, and a save that
 * writes over the version read, so the server refuses it when the file changed since.
 */
export function useWorktreeFile(connection: ServerConnection, { node, instance, worktree, path }: FilePlace) {
  const client = useMemo(
    () => workbenchClient(worktree, { node, instance, token: NO_TOKEN, fetch: connection.request }),
    [connection, node, instance, worktree]
  )
  const hash = useRef("")
  const [file, setFile] = useState<FileState>(LOADING)

  useEffect(() => {
    let current = true
    setFile(LOADING)
    client.read(path).then(
      (read) => {
        if (!current || read.status === 304) return
        hash.current = read.hash
        setFile(read.binary ? BINARY : { kind: "text", contents: new TextDecoder().decode(read.bytes) })
      },
      (error: unknown) => current && setFile({ kind: "failed", message: errorMessage(error) })
    )
    return () => {
      current = false
    }
  }, [client, path])

  async function save(text: string) {
    hash.current = (await client.write(path, text, hash.current)).hash
  }

  return { file, save }
}
