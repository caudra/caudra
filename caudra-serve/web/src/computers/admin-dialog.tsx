import { useState, type FormEvent } from "react"
import { LoaderCircleIcon, ShieldIcon } from "lucide-react"

import {
  ADMIN_ACCESS,
  ADMIN_ALLOWED,
  ADMIN_ALLOWED_DETAIL,
  ADMIN_RESTRICTED,
  ADMIN_RESTRICTED_DETAIL,
  adminBlocked,
  adminTitle,
  DRAFT_ADMIN_DETAIL,
  NEXT_START_DETAIL,
  SAVE,
  SAVING,
} from "@/computers/admin"
import type { AdminAccess, Computer } from "@/computers/api"
import { kindOf } from "@/computers/templates"
import type { NodeId } from "@/lib/node"
import { isComputerRefusal, useApp } from "@/store"
import { ServerText } from "#web/components/server-text"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { CANCEL } from "./create-dialog"
import { ChoiceCards, refusalText } from "./template-dialogs"

/** Sets the administrator access of a draft, or of an independent computer while it is stopped, and stays open on why
 * the node refused it. */
export function AdminDialog({ node, computer, close }: { node: NodeId; computer: Computer; close: () => void }) {
  const returnFocus = useFocusReturn(true)
  const change = useApp((state) => state.changeTemplates)
  const [chosen, setChosen] = useState<AdminAccess>(computer.admin ?? "allowed")
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<string | null>(null)
  const blocked = adminBlocked(computer)
  const ready = !busy && blocked === null && chosen !== computer.admin
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!ready) return
    setBusy(true)
    setFailure(null)
    const answer = await change(node, { action: "admin", id: computer.id, admin: chosen })
    setBusy(false)
    if (isComputerRefusal(answer)) setFailure(refusalText(answer))
    else close()
  }
  return (
    <Dialog open onOpenChange={(open) => { if (!open && !busy) close() }}>
      <DialogContent onCloseAutoFocus={returnFocus} className="sm:max-w-lg" data-testid="computer-admin-dialog">
        <DialogHeader>
          <DialogTitle>{adminTitle(computer.name)}</DialogTitle>
          <DialogDescription>{kindOf(computer) === "draft" ? DRAFT_ADMIN_DETAIL : NEXT_START_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogForm onSubmit={(event) => void submit(event)} noValidate>
          <DialogBody className="flex flex-col gap-3">
            <ChoiceCards
              label={ADMIN_ACCESS}
              value={chosen}
              choose={setChosen}
              disabled={busy || blocked !== null}
              choices={[
                { value: "allowed", label: ADMIN_ALLOWED, detail: ADMIN_ALLOWED_DETAIL },
                { value: "restricted", label: ADMIN_RESTRICTED, detail: ADMIN_RESTRICTED_DETAIL },
              ]}
            />
            {blocked && <Notice tone="warning" data-testid="computer-admin-stop-first">{blocked}</Notice>}
            {failure && <Notice tone="danger" role="alert" data-testid="computer-admin-failed"><ServerText message={failure} /></Notice>}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="outline" disabled={busy} onClick={close} className="pointer-coarse:min-h-11">{CANCEL}</Button>
            <Button type="submit" disabled={!ready} aria-busy={busy} className="pointer-coarse:min-h-11" data-testid="computer-admin-submit">
              {busy ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <ShieldIcon aria-hidden />}
              {busy ? SAVING : SAVE}
            </Button>
          </DialogFooter>
        </DialogForm>
      </DialogContent>
    </Dialog>
  )
}
