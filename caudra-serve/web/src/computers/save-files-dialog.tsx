import { useId, useState, type FormEvent } from "react"
import { CheckIcon, FileDownIcon, LoaderCircleIcon, PlusIcon, XIcon } from "lucide-react"

import type { Computer } from "@/computers/api"
import { ADD_PATH, FILE_PATH, FILE_PATH_HINT, fileName, pathProblem, removePathLabel, SAVE_DETAIL, SAVED, saveLabel, saveTitle, SAVING } from "@/computers/launches"
import type { NodeId } from "@/lib/node"
import { isComputerRefusal, useApp } from "@/store"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Field } from "#web/env/env-sections"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { downloadBlob } from "#web/media/client"
import { CANCEL } from "./create-dialog"
import { sentence } from "./parts"

/** How saving one chosen file went: not tried yet, saved, or why not. */
type Outcome = { state: "waiting" } | { state: "saved" } | { state: "failed"; error: string }

/** Downloads the files at the absolute paths the person lists from computer `computer`, one at a time, each through the
 * browser, after they reviewed the list. Says for each file whether it saved. */
export function SaveFilesDialog({ node, computer, close }: { node: NodeId; computer: Computer; close: () => void }) {
  const id = useId()
  const returnFocus = useFocusReturn(true)
  const exportFile = useApp((state) => state.exportComputerFile)
  const [typed, setTyped] = useState("")
  const [paths, setPaths] = useState<string[]>([])
  const [outcomes, setOutcomes] = useState<Record<string, Outcome>>({})
  const [busy, setBusy] = useState(false)
  const path = typed.trim()
  const problem = path === "" ? null : pathProblem(path, paths)
  const add = () => {
    if (path === "" || problem !== null) return
    setPaths([...paths, path])
    setTyped("")
  }
  const listed = path !== "" && problem === null ? [...paths, path] : paths
  const save = async (event: FormEvent) => {
    event.preventDefault()
    if (busy || listed.length === 0 || problem !== null) return
    add()
    setBusy(true)
    for (const chosen of listed) {
      if (outcomes[chosen]?.state === "saved") continue
      const answer = await exportFile(node, computer, chosen)
      const outcome: Outcome = isComputerRefusal(answer) ? { state: "failed", error: sentence(answer.error) } : { state: "saved" }
      if (!isComputerRefusal(answer)) downloadBlob(new Blob([answer as BlobPart]), fileName(chosen))
      setOutcomes((held) => ({ ...held, [chosen]: outcome }))
    }
    setBusy(false)
  }
  const waiting = listed.filter((chosen) => outcomes[chosen]?.state !== "saved")
  return (
    <Dialog open onOpenChange={(open) => { if (!open && !busy) close() }}>
      <DialogContent onCloseAutoFocus={returnFocus} className="sm:max-w-lg" data-testid="save-files-dialog">
        <DialogHeader>
          <DialogTitle>{saveTitle(computer.name)}</DialogTitle>
          <DialogDescription>{SAVE_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogForm onSubmit={(event) => void save(event)} noValidate>
          <DialogBody className="flex flex-col gap-3">
            <Field id={`${id}-path`} label={FILE_PATH} hint={FILE_PATH_HINT} problem={problem}>
              <div className="flex gap-2">
                <Input
                  id={`${id}-path`}
                  value={typed}
                  disabled={busy}
                  autoComplete="off"
                  autoCapitalize="none"
                  spellCheck={false}
                  aria-invalid={problem !== null}
                  aria-describedby={`${id}-path-hint`}
                  onChange={(event) => setTyped(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key !== "Enter") return
                    event.preventDefault()
                    add()
                  }}
                  className="min-w-0 flex-1 font-mono pointer-coarse:min-h-11"
                  data-testid="save-files-path"
                />
                <Button type="button" variant="outline" disabled={busy || path === "" || problem !== null} onClick={add} className="pointer-coarse:min-h-11" data-testid="save-files-add">
                  <PlusIcon aria-hidden />
                  {ADD_PATH}
                </Button>
              </div>
            </Field>
            {paths.length > 0 && (
              <ul className="flex flex-col gap-1" aria-label={FILE_PATH} data-testid="save-files-list">
                {paths.map((chosen) => {
                  const outcome = outcomes[chosen]
                  return (
                    <li key={chosen} className="flex min-h-8 items-start gap-2 text-sm pointer-coarse:min-h-11" data-testid="save-files-item" data-state={outcome?.state ?? "waiting"}>
                      <span className="flex min-w-0 flex-1 flex-col">
                        <span className="font-mono text-xs break-all">{chosen}</span>
                        {outcome?.state === "failed" && <span role="alert" className="text-xs text-destructive">{outcome.error}</span>}
                        {outcome?.state === "saved" && <span className="flex items-center gap-1 text-xs text-muted-foreground"><CheckIcon aria-hidden className="size-3" />{SAVED}</span>}
                      </span>
                      <Button type="button" variant="ghost" size="icon-sm" disabled={busy} aria-label={removePathLabel(chosen)} onClick={() => setPaths(paths.filter((held) => held !== chosen))} className="shrink-0 pointer-coarse:size-11">
                        <XIcon aria-hidden />
                      </Button>
                    </li>
                  )
                })}
              </ul>
            )}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="outline" disabled={busy} onClick={close} className="pointer-coarse:min-h-11">{CANCEL}</Button>
            <Button type="submit" disabled={busy || waiting.length === 0 || problem !== null} aria-busy={busy} className="pointer-coarse:min-h-11" data-testid="save-files-submit">
              {busy ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <FileDownIcon aria-hidden />}
              {busy ? SAVING : saveLabel(waiting.length)}
            </Button>
          </DialogFooter>
        </DialogForm>
      </DialogContent>
    </Dialog>
  )
}
