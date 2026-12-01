import { useEffect, useState } from "react"

import type { ChangeDiff as TurnDiff, TurnChanges } from "@/acp/changes"
import { FileLink } from "#web/chat/file-link"
import { ChangeDiff } from "#web/chat/change-diff"
import { DiffPending } from "#web/diff/pending"
import { changeTree, type ChangeNode } from "#web/changes/tree"
import { keepFoldInSight, measureHeader, STICKY_HEADER, STICKY_SCOPE } from "#web/chat/sticky"
import { useApp } from "@/store"

const KIND_MARKS = { added: "A", modified: "M", deleted: "D" } as const
const ROW =
  "flex min-h-11 w-full min-w-0 items-center gap-2 rounded-md px-2 text-left hover:bg-accent hover:text-accent-foreground"

function FileDiff({
  sessionId,
  messageId,
  path
}: {
  sessionId: string
  messageId: string
  path: string
}) {
  const changeDiff = useApp((state) => state.changeDiff)
  const [diff, setDiff] = useState<TurnDiff | string | null>(null)
  useEffect(() => {
    let current = true
    changeDiff(sessionId, messageId, path).then(
      (loaded) => current && setDiff(loaded),
      (error: unknown) =>
        current && setDiff(error instanceof Error ? error.message : "Could not load this diff.")
    )
    return () => {
      current = false
    }
  }, [changeDiff, sessionId, messageId, path])
  if (diff === null) return <DiffPending compact />
  if (typeof diff === "string")
    return (
      <p className="px-2 text-destructive" role="alert">
        {diff}
      </p>
    )
  return (
    <div className="flex min-w-0 flex-col gap-1 pb-2">
      {diff.edits.map((edit, index) =>
        edit.type === "shown" ? (
          <ChangeDiff key={index} path={path} view={edit} />
        ) : (
          <p key={index} className="px-2">
            This edit is too large to show here.
          </p>
        )
      )}
      {diff.truncated && <p className="px-2">An edit's result was cut short when it ran.</p>}
    </div>
  )
}

function Node({
  node,
  sessionId,
  messageId
}: {
  node: ChangeNode
  sessionId: string
  messageId: string
}) {
  const [open, setOpen] = useState(node.kind === "directory")
  return (
    <li className={`min-w-0 ${STICKY_SCOPE}`}>
      <button
        ref={measureHeader}
        className={`${ROW} ${STICKY_HEADER}`}
        aria-expanded={open}
        onClick={(event) => {
          if (open) keepFoldInSight(event.currentTarget)
          setOpen(!open)
        }}
      >
        <span aria-hidden>{open ? "▾" : "▸"}</span>
        <span className="min-w-0 flex-1 truncate font-mono">{node.name}</span>
        {node.kind === "file" && (
          <>
            <span title={node.change.kind}>{KIND_MARKS[node.change.kind]}</span>
            <span className="text-emerald-700 dark:text-emerald-400">+{node.change.additions}</span>
            <span className="text-red-700 dark:text-red-400">−{node.change.deletions}</span>
          </>
        )}
      </button>
      {open &&
        (node.kind === "directory" ? (
          <ul className="pl-4">
            {node.children.map((child) => (
              <Node key={child.path} node={child} sessionId={sessionId} messageId={messageId} />
            ))}
          </ul>
        ) : (
          <div className="flex min-w-0 flex-col gap-1 pl-4">
            {node.change.kind !== "deleted" && (
              <span className="px-2">
                <FileLink path={node.path}>Open in Files</FileLink>
              </span>
            )}
            <FileDiff sessionId={sessionId} messageId={messageId} path={node.path} />
          </div>
        ))}
    </li>
  )
}

export default function TurnFiles({ sessionId, turn }: { sessionId: string; turn: TurnChanges }) {
  return (
    <div className="min-w-0">
      <ul aria-label="Changed files">
        {changeTree(turn.files).map((node) => (
          <Node key={node.path} node={node} sessionId={sessionId} messageId={turn.messageId} />
        ))}
      </ul>
      {turn.omittedFiles > 0 && (
        <p className="px-2">{turn.omittedFiles} more files are not listed.</p>
      )}
    </div>
  )
}
