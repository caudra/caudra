import { useContext, useMemo, useState } from "react"

import { clipText } from "@/chat/budget"
import { ChangeDiff } from "#web/chat/change-diff"
import { FileLink } from "#web/chat/file-link"
import { useStickToEnd } from "#web/chat/following-window"
import { More } from "#web/chat/show-more"
import { STICKY_HEADER, STICKY_SCOPE } from "#web/chat/sticky"
import { Entries, LiveOutput, NotApplied, Text, type BodyProps } from "#web/chat/tools/bodies/kit"
import { filesOf, LINE_KINDS, MAX_DIFF_CHARS, NOT_APPLIED, NOTHING_WRITTEN, PROPOSED, sameFile, useEditView, type Edit, type FileEdit } from "@/chat/tools/edit"
import { ServicesContext } from "@/chat/transcript"
import { DiffPending } from "#web/diff/pending"
import { outputMedia } from "@/media/model"
import { MediaRow } from "#web/media/row"

/** A patch as text, each line coloured by what it does, a page at a time. */
function PatchText({ patch }: { patch: string }) {
  const [pages, setPages] = useState(1)
  const { shown, hidden, uncounted } = clipText(patch, pages)
  const scroller = useStickToEnd<HTMLPreElement>(shown, useContext(LiveOutput))
  return (
    <>
      <pre {...scroller} className="tool-text tool-patch">
        {shown.split("\n").map((line, index) => (
          <div key={index} data-kind={LINE_KINDS[line[0]]}>
            {line}
          </div>
        ))}
      </pre>
      <More hidden={hidden} uncounted={uncounted} onMore={() => setPages(pages + 1)} />
    </>
  )
}

/** One file's change, proposed while the call is written and applied once it
 * ran. The same node draws both under the name it was proposed under: the
 * proposed patch stays until the server's view of the applied change arrives,
 * so the card never empties or flashes in between. A change that did not land
 * stays proposed and says so. */
function FileChange({ edit, multiple }: { edit: FileEdit; multiple: boolean }) {
  const { editDiff } = useContext(ServicesContext)
  const live = useContext(LiveOutput)
  const notApplied = useContext(NotApplied)
  const { path, before = "", after = "", patch } = edit
  const [proposed, setProposed] = useState<string | null>(null)
  const [named, setNamed] = useState(path)
  if (live && patch !== undefined && patch !== proposed) setProposed(patch)
  if (!sameFile(path, named)) setNamed(path)
  const oversized = before.length + after.length + (patch?.length ?? 0) > MAX_DIFF_CHARS
  const landed = !live && !notApplied
  const view = useEditView(editDiff, oversized || !landed ? null : patch === undefined ? { path, before, after } : { patch })
  return (
    <div className={`tool-change ${STICKY_SCOPE}`} data-state={landed ? "applied" : "proposed"} {...(multiple && { role: "group", "aria-label": named })}>
      <p className={`tool-change-roster ${STICKY_HEADER} max-sm:in-[.tool[data-nested]]:static!`}>
        <FileLink path={named} />
        {edit.additions !== undefined && <span className="text-emerald-700 dark:text-emerald-300">+{edit.additions}</span>}
        {edit.deletions !== undefined && <span className="text-red-700 dark:text-red-300">−{edit.deletions}</span>}
        {edit.truncated && <span>Partial patch</span>}
        {!landed && <span className="tool-change-state">{notApplied ? NOT_APPLIED : PROPOSED}</span>}
      </p>
      {view ? (
        <ChangeDiff path={path} view={view} />
      ) : view === undefined ? (
        proposed === null ? (
          <DiffPending compact />
        ) : (
          <PatchText patch={proposed} />
        )
      ) : patch !== undefined ? (
        <PatchText patch={patch} />
      ) : oversized ? (
        <Text text={after} />
      ) : (
        <ChangeDiff path={path} view={{ before, after }} />
      )}
    </div>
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
      <Entries entries={files}>{(file, index) => <FileChange key={index} edit={file} multiple={files.length > 1} />}</Entries>
    </NotApplied>
  )
}
