import { useContext, useMemo, useRef, useState } from "react"

import { clipText } from "@/chat/budget"
import { ChangeDiff, useEditView } from "#web/chat/change-diff"
import { FileLink } from "#web/chat/file-link"
import { useStickToEnd } from "#web/chat/following-window"
import { More } from "#web/chat/show-more"
import { Entries, LiveOutput, NotApplied, Text, type BodyProps, type OutputOf } from "#web/chat/tools/bodies/kit"
import { PROBLEM_LABELS } from "@/chat/tools/model"
import { ServicesContext } from "@/chat/transcript"
import { DiffPending } from "#web/diff/pending"
import { outputMedia } from "@/media/model"
import { MediaRow } from "#web/media/row"

/** Past this many characters, an edit shows as text rather than as a diff. */
const MAX_DIFF_CHARS = 256 * 1024
const LINE_KINDS: Record<string, string> = { "+": "added", "-": "removed", "@": "hunk" }
const FILE_HEADERS = ["+++", "---"]
const HUNK = "@@"
export const PROPOSED = "Proposed"
export const NOT_APPLIED = PROBLEM_LABELS.notApplied.state
export const NOTHING_WRITTEN = "Nothing was written."

type Edit = OutputOf<"Diff"> | OutputOf<"WriteCode"> | OutputOf<"Patch">
interface FileEdit {
  path: string
  before?: string
  after?: string
  patch?: string
  /** Unknown for a diff whose summary is not a patch. */
  additions?: number
  deletions?: number
  truncated?: boolean
}

/** How many lines a unified patch adds and removes, and nothing for a summary with no hunk to count. */
function counted(patch: string): Pick<FileEdit, "additions" | "deletions"> {
  const lines = patch.split("\n")
  if (!lines.some((line) => line.startsWith(HUNK))) return {}
  let additions = 0
  let deletions = 0
  for (const line of lines) {
    if (FILE_HEADERS.some((header) => line.startsWith(header))) continue
    if (line[0] === "+") additions++
    else if (line[0] === "-") deletions++
  }
  return { additions, deletions }
}

/** The files an edit changed. A diff's summary is its patch, so it is only counted. */
function filesOf(value: Edit): FileEdit[] {
  if ("files" in value) return value.files
  if ("lines" in value) return [{ path: value.path, before: "", after: value.lines.join("\n"), additions: value.lines.length, deletions: 0 }]
  return [{ path: value.path, before: value.before, after: value.after, ...counted(value.summary) }]
}

/** Whether two paths name the same file, one relative to the session and one absolute. */
function sameFile(path: string, named: string): boolean {
  return path === named || path.endsWith(`/${named}`) || named.endsWith(`/${path}`)
}

/** A patch as text, each line coloured by what it does, a page at a time. */
function PatchText({ patch }: { patch: string }) {
  const [pages, setPages] = useState(1)
  const { shown, hidden, uncounted } = clipText(patch, pages)
  const scroller = useStickToEnd<HTMLPreElement>(shown, useContext(LiveOutput))
  return (
    <div className="flex flex-col">
      <pre {...scroller} className="tool-text tool-patch">
        {shown.split("\n").map((line, index) => (
          <div key={index} data-kind={LINE_KINDS[line[0]]}>
            {line}
          </div>
        ))}
      </pre>
      <More hidden={hidden} uncounted={uncounted} onMore={() => setPages(pages + 1)} />
    </div>
  )
}

/** One file's change, proposed while the call is written and applied once it
 * ran. The same node draws both under the name it was proposed under: the
 * proposed patch stays until the server's view of the applied change arrives,
 * so the card never empties or flashes in between. A change that did not land
 * stays proposed and says so. */
function FileChange({ edit }: { edit: FileEdit }) {
  const { editDiff } = useContext(ServicesContext)
  const live = useContext(LiveOutput)
  const notApplied = useContext(NotApplied)
  const proposed = useRef<string | null>(null)
  const named = useRef(edit.path)
  const { path, before = "", after = "", patch } = edit
  if (live && patch !== undefined) proposed.current = patch
  if (!sameFile(path, named.current)) named.current = path
  const oversized = before.length + after.length + (patch?.length ?? 0) > MAX_DIFF_CHARS
  const landed = !live && !notApplied
  const view = useEditView(editDiff, oversized || !landed ? null : patch === undefined ? { path, before, after } : { patch })
  return (
    <section className="tool-change" data-state={landed ? "applied" : "proposed"}>
      <p className="tool-change-roster">
        <FileLink path={named.current} />
        {edit.additions !== undefined && <span className="text-emerald-700 dark:text-emerald-300">+{edit.additions}</span>}
        {edit.deletions !== undefined && <span className="text-red-700 dark:text-red-300">−{edit.deletions}</span>}
        {edit.truncated && <span>Partial patch</span>}
        {!landed && <span className="tool-change-state">{notApplied ? NOT_APPLIED : PROPOSED}</span>}
      </p>
      <div className="tool-change-body">
        {view ? (
          <ChangeDiff path={path} view={view} />
        ) : view === undefined ? (
          proposed.current === null ? (
            <DiffPending compact />
          ) : (
            <PatchText patch={proposed.current} />
          )
        ) : patch !== undefined ? (
          <PatchText patch={patch} />
        ) : oversized ? (
          <Text text={after} />
        ) : (
          <ChangeDiff path={path} view={{ before, after }} />
        )}
      </div>
    </section>
  )
}

/** Every kind of file change: an edit, a new file, a patch over many files,
 * proposed or applied. One body for all three kinds, its files kept by
 * position, so a proposed patch becomes the applied diff or new file in place.
 * A patch the host says it did not write stays the proposal it was. */
export function EditBody({ value }: BodyProps<Edit>) {
  const files = useMemo(() => filesOf(value), [value])
  const inherited = useContext(NotApplied)
  const unwritten = "applied" in value && value.applied === false
  return (
    <NotApplied value={inherited || unwritten}>
      {unwritten && <p data-testid="nothing-written">{NOTHING_WRITTEN}</p>}
      {"byte_count" in value && (
        <>
          <p>{value.byte_count.toLocaleString()} bytes written</p>
          {outputMedia({ WriteCode: value }).map((item) => (
            <MediaRow key={item.title} item={item} />
          ))}
        </>
      )}
      <Entries entries={files}>{(file, index) => <FileChange key={index} edit={file} />}</Entries>
    </NotApplied>
  )
}
