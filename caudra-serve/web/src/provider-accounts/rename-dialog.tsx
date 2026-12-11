import { useId, useRef, useState, type FormEvent } from "react"

import type { ProviderAccountPool } from "@/provider-accounts/api"
import { CANCEL, nameProblem, NEW_NAME, RENAME, RENAME_DETAIL, RENAME_PROVIDER_ACCOUNT, SAVE_BEFORE_RENAMING, type RenameFailure } from "@/provider-accounts/rename"
import type { ProviderAccountsEditor } from "@/headless/use-provider-accounts-editor"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"

/** The rename button of `provider`'s account `name`, which takes focus once a rename gave the account that name. */
const renameButton = (provider: string, name: string) =>
  document.querySelector<HTMLElement>(`[data-testid="provider-pool"][data-provider="${CSS.escape(provider)}"] [data-testid="rename-provider-account"][data-name="${CSS.escape(name)}"]`)

/** Renames `provider`'s account `from`, refused while the page holds unsaved edits. `renamed` hears each rename the
 * node made. */
export function RenameProviderAccountDialog({ provider, from, editor, close, renamed }: { provider: ProviderAccountPool; from: string | null; editor: ProviderAccountsEditor; close: () => void; renamed: () => void }) {
  const open = from !== null
  const returnFocus = useFocusReturn(open)
  const renamedTo = useRef<string | null>(null)
  return (
    <Dialog open={open} onOpenChange={(next) => !next && !editor.saving && close()}>
      <DialogContent
        data-testid="rename-provider-account-dialog"
        onCloseAutoFocus={(event) => {
          returnFocus(event)
          const to = renamedTo.current
          renamedTo.current = null
          const button = to === null || event.defaultPrevented ? null : renameButton(provider.provider, to)
          if (button) {
            event.preventDefault()
            button.focus()
          }
        }}
      >
        <DialogHeader>
          <DialogTitle>{RENAME_PROVIDER_ACCOUNT}</DialogTitle>
          <DialogDescription>{RENAME_DETAIL}</DialogDescription>
        </DialogHeader>
        {from !== null && <RenameForm key={from} provider={provider} from={from} editor={editor} close={close} renamed={(name) => { renamedTo.current = name; renamed() }} />}
      </DialogContent>
    </Dialog>
  )
}

function RenameForm({ provider, from, editor, close, renamed }: { provider: ProviderAccountPool; from: string; editor: ProviderAccountsEditor; close: () => void; renamed: (to: string) => void }) {
  const [name, setName] = useState(from)
  const [failure, setFailure] = useState<RenameFailure | null>(null)
  const [pending, setPending] = useState(false)
  const typed = name.trim()
  const problem = typed === "" || typed === from ? null : nameProblem(typed)
  const unsaved = editor.changes > 0
  const ready = editor.rename !== undefined && !pending && !unsaved && problem === null && typed !== "" && typed !== from
  const id = useId()
  const onSubmit = async (event: FormEvent) => {
    event.preventDefault()
    if (!ready || !editor.rename) return
    setPending(true)
    const failed = await editor.rename(provider, from, typed)
    setPending(false)
    setFailure(failed)
    if (failed === null) {
      renamed(typed)
      close()
    }
  }
  return (
    <DialogForm onSubmit={(event) => void onSubmit(event)}>
      <DialogBody className="flex flex-col gap-2">
        <Label htmlFor={id}>{NEW_NAME}</Label>
        <Input
          id={id} autoFocus value={name} disabled={pending} aria-invalid={problem !== null} autoComplete="off" spellCheck={false}
          onChange={(event) => { setName(event.target.value); setFailure(null) }} data-testid="rename-provider-account-name"
        />
        {problem && <p role="alert" className="text-xs text-destructive" data-testid="rename-provider-account-problem">{problem}</p>}
        {unsaved && <Notice tone="warning" data-testid="rename-provider-account-unsaved">{SAVE_BEFORE_RENAMING}</Notice>}
        {failure && <Notice tone={failure.kind === "reread" ? "warning" : "danger"} role="alert" data-testid="rename-provider-account-failure">{failure.message}</Notice>}
      </DialogBody>
      <DialogFooter>
        <Button type="button" variant="outline" disabled={pending} onClick={close}>{CANCEL}</Button>
        <Button type="submit" disabled={!ready} data-testid="rename-provider-account-submit">{RENAME}</Button>
      </DialogFooter>
    </DialogForm>
  )
}
