"use dom"

import { DomPage } from "~/dom/page"

import type { DOMProps } from "expo/dom"
import { useEffect, useRef, useState } from "react"

import type { ChangeDiff as TurnDiff } from "@/acp/changes"
import { ChangeDiff } from "#web/chat/change-diff"
import { changedFilesLabel, changeTotals, changeTree, unreportedEditsExplanation, type ChangeNode } from "#web/changes/tree"
import { DiffPending } from "#web/diff/pending"
import type { ChangeSection } from "~/workbench/changes"

const KIND_MARKS = { added: "A", modified: "M", deleted: "D" } as const
const OPEN_MARK = "▾"
const CLOSED_MARK = "▸"
const OPEN_FILE = "Open in editor"
const TOO_LARGE = "This edit is too large to show here."
const TRUNCATED = "An edit's result was cut short when it ran."
const LOADING = "Loading changes…"
const NOTHING = "No turn of this session changed files."
const ROW = "flex min-h-11 w-full min-w-0 items-center gap-2 rounded-md px-2 text-left hover:bg-accent hover:text-accent-foreground"

type LoadDiff = (messageId: string, path: string) => Promise<TurnDiff | string>
type Actions = { loadDiff: LoadDiff; openFile: (path: string) => void }

function omittedText(count: number): string {
  return `${count} more ${count === 1 ? "file is" : "files are"} not listed.`
}

function FileDiff({ messageId, path, actions }: { messageId: string; path: string; actions: Actions }) {
  const [diff, setDiff] = useState<TurnDiff | string | null>(null)
  useEffect(() => {
    let current = true
    void actions.loadDiff(messageId, path).then((loaded) => current && setDiff(loaded))
    return () => {
      current = false
    }
  }, [actions, messageId, path])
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
            {TOO_LARGE}
          </p>
        )
      )}
      {diff.truncated && <p className="px-2">{TRUNCATED}</p>}
    </div>
  )
}

function Node({ node, messageId, actions }: { node: ChangeNode; messageId: string; actions: Actions }) {
  const [open, setOpen] = useState(node.kind === "directory")
  return (
    <li className="min-w-0">
      <button type="button" className={ROW} aria-expanded={open} onClick={() => setOpen(!open)}>
        <span aria-hidden>{open ? OPEN_MARK : CLOSED_MARK}</span>
        <span className="min-w-0 flex-1 truncate font-mono text-sm">{node.name}</span>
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
              <Node key={child.path} node={child} messageId={messageId} actions={actions} />
            ))}
          </ul>
        ) : (
          <div className="flex min-w-0 flex-col gap-1 pl-4">
            {node.change.kind !== "deleted" && (
              <button type="button" className="self-start px-2 py-2 text-sm underline underline-offset-4" onClick={() => actions.openFile(node.path)}>
                {OPEN_FILE}
              </button>
            )}
            <FileDiff messageId={messageId} path={node.path} actions={actions} />
          </div>
        ))}
    </li>
  )
}

function Section({ section: { prompt, turn }, actions }: { section: ChangeSection; actions: Actions }) {
  const { additions, deletions } = changeTotals(turn.files)
  return (
    <section className="flex min-w-0 flex-col gap-1 border-b py-3" data-testid="changes-turn">
      <h2 className="truncate px-2 font-medium">{prompt}</h2>
      <p className="px-2 text-sm text-muted-foreground">{changedFilesLabel(turn.files.length + turn.omittedFiles, additions, deletions)}</p>
      {turn.mayMissEdits && <p className="px-2 text-xs text-muted-foreground">{unreportedEditsExplanation(turn.unreportedBy)}</p>}
      <ul aria-label={prompt}>
        {changeTree(turn.files).map((node) => (
          <Node key={node.path} node={node} messageId={turn.messageId} actions={actions} />
        ))}
      </ul>
      {turn.omittedFiles > 0 && <p className="px-2 text-sm">{omittedText(turn.omittedFiles)}</p>}
    </section>
  )
}

/** The files a session's turns changed, newest turn first; each file opens to its diff. */
export default function ChangesDom({
  sections,
  complete,
  dark,
  loadDiff,
  openFile,
}: {
  sections: ChangeSection[]
  /** Every page of the session's changes is in. */
  complete: boolean
  dark: boolean
  /** One file's change in one turn, or why it could not be read. */
  loadDiff: LoadDiff
  openFile: (path: string) => Promise<void>
  dom?: DOMProps
}) {
  const callbacks = useRef({ loadDiff, openFile })
  callbacks.current = { loadDiff, openFile }
  const [actions] = useState<Actions>(() => ({
    loadDiff: (messageId, path) => callbacks.current.loadDiff(messageId, path),
    openFile: (path) => void callbacks.current.openFile(path),
  }))
  return (
    <DomPage dark={dark}>
      <div className="min-h-0 flex-1 overflow-y-auto px-2 text-sm" data-testid="changes">
        {sections.map((section) => (
          <Section key={section.turn.messageId} section={section} actions={actions} />
        ))}
        {sections.length === 0 && <p className="p-2 text-muted-foreground">{complete ? NOTHING : LOADING}</p>}
      </div>
    </DomPage>
  )
}
