import { useRef, useState } from "react"
import { toast } from "sonner"

import { AlertDialog, AlertDialogBody, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from "#web/components/ui/alert-dialog"
import { Button } from "#web/components/ui/button"
import { counted } from "#web/lib/clipboard"
import { errorMessage } from "@/lib/error-message"
import type { UploadCheck } from "@/workbench/schema"
import { entriesOf } from "./batch"
import { fromFiles, type UploadSet } from "./items"
import { uploadWithProgress } from "./progress"
import type { UploadClient } from "./store"

/** How many clashing paths the conflict dialog lists before it counts the rest. */
export const LISTED_CONFLICTS = 50

/** What the progress card calls the worktree at `root`: its folder's name. */
export const placeOf = (root: string) => root.split("/").at(-1) || root

/** Where an upload goes: a worktree, by its client, and what follows it. */
export type Destination = {
  client: UploadClient & { uploadCheck: (paths: string[]) => Promise<UploadCheck> }
  /** What the progress card calls the worktree's root. */
  place: string
  settle: (paths: ReadonlySet<string>) => Promise<unknown>
  /** Selects `path` in the Files tree. */
  reveal: (path: string) => void
  finished?: (paths: string[]) => void
}

export type Conflict = {
  where: string
  existing: string[]
  /** What the entries in the way are called. */
  kind: "file" | "item"
  /** What Replace and Skip existing do. */
  detail: string
  go: (replace: boolean) => void
}

/** Uploads into a worktree: `upload` checks what is in the way, asks once whether to replace
 * the files already there, then starts the batch. `parts` holds the dialog, which the caller renders. */
export function useUploadFlow() {
  const [conflict, setConflict] = useState<Conflict | null>(null)
  const upload = async ({ client, place, settle, reveal, finished }: Destination, folder: string, set: UploadSet) => {
    if (set.files.length + set.folders.length === 0) return
    let check: UploadCheck
    try { check = await client.uploadCheck(set.files.map(file => file.path)) }
    catch (error) { toast.error(errorMessage(error)); return }
    const shown = set.files[0]?.path ?? set.folders[0]!
    const go = (replace: boolean) => uploadWithProgress({
      client, target: folder, place, entries: entriesOf(set, check, replace), files: set.files, settle, reveal: () => reveal(shown), finished,
    })
    if (check.existing.length === 0) go(false)
    else {
      const one = check.existing.length === 1
      setConflict({ where: folder || place, existing: check.existing, kind: "file", detail: `Replace ${one ? "it" : "them"} with the uploaded ${one ? "file" : "files"}, or upload only the others.`, go })
    }
  }
  return { upload, parts: conflict && <ConflictDialog conflict={conflict} close={() => setConflict(null)} /> }
}

/** {@link useUploadFlow} into `destination`, and `pick` lets the user choose files or a folder first. */
export function useUploads(destination: Destination) {
  const flow = useUploadFlow()
  const target = useRef("")
  const filesInput = useRef<HTMLInputElement>(null)
  const folderInput = useRef<HTMLInputElement>(null)
  const upload = (folder: string, set: UploadSet) => flow.upload(destination, folder, set)

  const pick = (folder: string, whole: boolean) => {
    target.current = folder
    ;(whole ? folderInput : filesInput).current?.click()
  }

  const picked = (input: HTMLInputElement) => {
    const files = [...input.files ?? []]
    input.value = ""
    void upload(target.current, fromFiles(target.current, files))
  }

  const parts = <>
    <input ref={filesInput} type="file" multiple hidden aria-label="Files to upload" onChange={event => picked(event.currentTarget)} />
    <input ref={input => { folderInput.current = input; input?.setAttribute("webkitdirectory", "") }} type="file" hidden aria-label="Folder to upload" onChange={event => picked(event.currentTarget)} />
    {flow.parts}
  </>
  return { upload, pick, parts }
}

export function ConflictDialog({ conflict: { where, existing, kind, detail, go }, close }: { conflict: Conflict; close: () => void }) {
  const choose = (replace: boolean) => { close(); go(replace) }
  const more = existing.length - LISTED_CONFLICTS
  return <AlertDialog open onOpenChange={open => { if (!open) close() }}>
    <AlertDialogContent className="workbench sm:max-w-md">
      <AlertDialogHeader>
        <AlertDialogTitle>{existing.length > 1 ? counted(existing.length, kind, `${kind}s`) : kind === "file" ? "A file" : "An item"} already {existing.length === 1 ? "exists" : "exist"} in {where}</AlertDialogTitle>
        <AlertDialogDescription>{detail}</AlertDialogDescription>
      </AlertDialogHeader>
      <AlertDialogBody>
        <ul aria-label={kind === "file" ? "Files already there" : "Items already there"} className="max-h-48 space-y-0.5 overflow-auto rounded-md border bg-muted/30 p-2 font-mono text-xs">
          {existing.slice(0, LISTED_CONFLICTS).map(path => <li key={path} className="truncate" title={path}>{path}</li>)}
          {more > 0 && <li className="font-sans text-muted-foreground">and {counted(more, "more", "more")}</li>}
        </ul>
      </AlertDialogBody>
      <AlertDialogFooter>
        <AlertDialogCancel>Cancel</AlertDialogCancel>
        <Button variant="outline" onClick={() => choose(false)}>Skip existing</Button>
        <Button variant="destructive" onClick={() => choose(true)}>Replace</Button>
      </AlertDialogFooter>
    </AlertDialogContent>
  </AlertDialog>
}
