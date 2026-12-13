import { useId, useState, type FormEvent } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"
import { DialogHelpTitle } from "#web/docs/help-button"
import { CLASS_HELP } from "#web/models/endpoint-dialog"
import type { NodeModels } from "@/headless/use-models"
import type { ClassReply, ModelClass } from "@/models/api"
import { NEW_NAME, nodesFollow, RENAME_DETAIL, renameProblem, renameTitle } from "@/models/form"

export const RENAME = "Rename"
export const CANCEL = "Cancel"

/** Renames the node's own endpoint `from`, and stays open on why the node refused, if it did. */
export function RenameEndpointDialog({ kind, reply, from, models, close }: { kind: ModelClass; reply: ClassReply; from: string; models: NodeModels; close: () => void }) {
  const [name, setName] = useState(from)
  const [failure, setFailure] = useState<string | null>(null)
  const id = useId()
  const typed = name.trim()
  const problem = renameProblem(typed, from, reply.endpoints)
  const ready = !models.busy && problem === null && typed !== from
  const lent = reply.endpoints.find((endpoint) => endpoint.source === "own" && endpoint.name === from)?.lent_to?.length ?? 0
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!ready) return
    const refused = await models.rename(kind, from, typed)
    if (refused === null) close()
    else setFailure(refused)
  }
  return (
    <Dialog open onOpenChange={(open) => { if (!open && !models.busy) close() }}>
      <DialogContent className="sm:max-w-md" data-testid="model-rename-dialog">
        <DialogHeader>
          <DialogHelpTitle topic={CLASS_HELP[kind]}>{renameTitle(from)}</DialogHelpTitle>
          <DialogDescription>{RENAME_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogForm onSubmit={(event) => void submit(event)}>
          <DialogBody className="flex flex-col gap-2">
            <Label htmlFor={id}>{NEW_NAME}</Label>
            <Input
              id={id} autoFocus value={name} disabled={models.busy} aria-invalid={problem !== null} autoComplete="off" autoCapitalize="none" spellCheck={false}
              onChange={(event) => { setName(event.target.value); setFailure(null) }} data-testid="model-rename-name"
            />
            {lent > 0 && <p className="text-sm text-muted-foreground" data-testid="model-rename-nodes">{nodesFollow(lent)}</p>}
            {problem && <p role="alert" className="text-xs text-destructive" data-testid="model-rename-problem">{problem}</p>}
            {failure && <Notice tone="danger" role="alert" data-testid="model-rename-failed">{failure}</Notice>}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="outline" disabled={models.busy} onClick={close}>{CANCEL}</Button>
            <Button type="submit" disabled={!ready} data-testid="model-rename-submit">{RENAME}</Button>
          </DialogFooter>
        </DialogForm>
      </DialogContent>
    </Dialog>
  )
}
