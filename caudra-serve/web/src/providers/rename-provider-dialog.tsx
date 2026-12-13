import { useId, useState, type FormEvent } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"
import { DialogHelpTitle } from "#web/docs/help-button"
import type { ProviderManager } from "@/headless/use-providers"
import { SAVE_BEFORE_RENAMING } from "@/provider-accounts/rename"
import type { Provider } from "@/providers/api"
import { NEW_SLUG, nodesFollow, RENAME_PROVIDER, RENAMED_WARNINGS, renameDetail, slugProblem, warningText } from "@/providers/rename"
import { P } from "@/providers/text"

/** Renames the custom provider `entry`, refused while the page holds unsaved edits. `renamed` hears the rename, and
 * the dialog then stays open on what the node could not carry over, if anything. */
export function RenameProviderDialog({ manager, entry, unsaved, close, renamed }: { manager: ProviderManager; entry: Provider; unsaved: boolean; close: () => void; renamed: () => void }) {
  const [slug, setSlug] = useState(entry.slug)
  const [warnings, setWarnings] = useState<string[] | null>(null)
  const id = useId()
  const lent = entry.lent_to?.length ?? 0
  const typed = slug.trim()
  const taken = manager.data?.providers.map((provider) => provider.slug) ?? []
  const problem = typed === "" || typed === entry.slug ? null : slugProblem(typed, taken, lent > 0)
  const ready = !manager.busy && !manager.stale && !unsaved && problem === null && typed !== "" && typed !== entry.slug
  const onSubmit = async (event: FormEvent) => {
    event.preventDefault()
    if (!ready) return
    const answered = await manager.rename(entry.slug, typed)
    if (answered === null) return
    renamed()
    const texts = answered.flatMap((warning) => warningText(warning) ?? [])
    if (texts.length === 0) close()
    else setWarnings(texts)
  }
  return (
    <Dialog open onOpenChange={(open) => { if (!open && (warnings !== null || !manager.busy)) close() }}>
      <DialogContent data-testid="rename-provider-dialog">
        <DialogHeader>
          <DialogHelpTitle topic="providers-rename">{RENAME_PROVIDER}</DialogHelpTitle>
          <DialogDescription>{renameDetail(entry.slug)}</DialogDescription>
          {lent > 0 && <p className="text-sm text-muted-foreground" data-testid="rename-provider-nodes">{nodesFollow(lent)}</p>}
        </DialogHeader>
        {warnings ? <>
          <DialogBody>
            <Notice tone="warning" data-testid="rename-provider-warnings">
              <p>{RENAMED_WARNINGS}</p>
              <ul className="list-disc pl-5">{warnings.map((text) => <li key={text}>{text}</li>)}</ul>
            </Notice>
          </DialogBody>
          <DialogFooter><Button onClick={close}>{P.close}</Button></DialogFooter>
        </> : (
          <DialogForm onSubmit={(event) => void onSubmit(event)}>
            <DialogBody className="flex flex-col gap-2">
              <Label htmlFor={id}>{NEW_SLUG}</Label>
              <Input
                id={id} autoFocus value={slug} disabled={manager.busy} aria-invalid={problem !== null} autoComplete="off" spellCheck={false}
                onChange={(event) => { setSlug(event.target.value); manager.clearError() }} data-testid="rename-provider-slug"
              />
              {problem && <p role="alert" className="text-xs text-destructive" data-testid="rename-provider-problem">{problem}</p>}
              {unsaved && <Notice tone="warning" data-testid="rename-provider-unsaved">{SAVE_BEFORE_RENAMING}</Notice>}
              {manager.error && (
                <Notice tone="danger" role="alert" data-testid="rename-provider-failure" action={manager.stale && <Button type="button" variant="outline" disabled={manager.busy} onClick={() => void manager.reload()}>{P.reload}</Button>}>
                  {manager.error}
                </Notice>
              )}
            </DialogBody>
            <DialogFooter>
              <Button type="button" variant="outline" disabled={manager.busy} onClick={close}>{P.cancel}</Button>
              <Button type="submit" disabled={!ready} data-testid="rename-provider-submit">{P.rename}</Button>
            </DialogFooter>
          </DialogForm>
        )}
      </DialogContent>
    </Dialog>
  )
}
