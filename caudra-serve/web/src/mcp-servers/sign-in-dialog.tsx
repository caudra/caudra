import { useId, useState, type FormEvent } from "react"
import { ExternalLinkIcon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogClose, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { DialogHelpTitle } from "#web/docs/help-button"
import type { McpSignIn } from "@/headless/use-mcp-servers"

export const signInTitle = (name: string) => `Sign in to ${name}`
export const SIGN_IN_DETAIL = "Sign in on the authorization server's page. It then sends your browser to an address that may not load. Copy that whole address from the address bar and paste it here."
export const OPEN_SIGN_IN = "Open the sign-in page"
export const PASTED_LABEL = "Address you landed on"
export const pastedHint = (redirect: string) => `It starts with ${redirect}`
export const FINISH = "Finish sign-in"
export const FINISHING = "Finishing…"
export const CANCEL = "Cancel"
export const START_AGAIN = "Start again"
const FIELD_CLASS = "pointer-coarse:min-h-11"

/** Where a redirect lands, without anything after the path. */
function landing(redirect: string): string {
  try {
    const url = new URL(redirect)
    return `${url.origin}${url.pathname}`
  } catch {
    return redirect
  }
}

/** The paste step of a sign-in `signIn` began: the page to open, and the field for the address it lands on. */
export function McpSignInDialog({ signIn }: { signIn: McpSignIn }) {
  const id = useId()
  const [pasted, setPasted] = useState("")
  const { signing } = signIn
  const submit = (event: FormEvent) => {
    event.preventDefault()
    if (pasted.trim() === "") return
    void signIn.finish(pasted)
    setPasted("")
  }
  const openChange = (open: boolean) => {
    if (open) return
    setPasted("")
    signIn.close()
  }
  return (
    <Dialog open={signing !== null} onOpenChange={openChange}>
      <DialogContent className="sm:max-w-md" data-testid="mcp-sign-in-dialog">
        <DialogHeader>
          <DialogHelpTitle topic="mcp-sign-in">{signInTitle(signing?.name ?? "")}</DialogHelpTitle>
          <DialogDescription>{SIGN_IN_DETAIL}</DialogDescription>
        </DialogHeader>
        {signing && !signing.begun && (
          <>
            <DialogBody>
              {signIn.finishFailure && <Notice tone="danger" role="alert" data-testid="mcp-sign-in-failed">{signIn.finishFailure}</Notice>}
            </DialogBody>
            <DialogFooter>
              <DialogClose asChild><Button type="button" variant="outline" className={FIELD_CLASS}>{CANCEL}</Button></DialogClose>
              <Button type="button" disabled={signIn.beginning} onClick={() => void signIn.start(signing.name)} className={FIELD_CLASS} data-testid="mcp-sign-in-again">{START_AGAIN}</Button>
            </DialogFooter>
          </>
        )}
        {signing?.begun && (
          <DialogForm onSubmit={submit} noValidate>
            <DialogBody className="flex flex-col gap-3">
              <a className="inline-flex items-center gap-1 self-start text-sm text-primary underline-offset-2 hover:underline" href={signing.begun.authorize_url} target="_blank" rel="noreferrer" data-testid="mcp-sign-in-open">
                {OPEN_SIGN_IN}
                <ExternalLinkIcon aria-hidden className="size-3.5" />
              </a>
              <div className="flex flex-col gap-1 text-sm">
                <label htmlFor={`${id}-pasted`} className="font-medium">{PASTED_LABEL}</label>
                <Input id={`${id}-pasted`} type="url" inputMode="url" autoComplete="off" spellCheck={false} autoCapitalize="none" value={pasted} onChange={(event) => setPasted(event.target.value)} aria-describedby={`${id}-hint`} className={FIELD_CLASS} data-testid="mcp-sign-in-pasted" />
                <span id={`${id}-hint`} className="text-xs break-all text-muted-foreground">{pastedHint(landing(signing.begun.redirect_uri))}</span>
              </div>
              {signIn.finishFailure && <Notice tone="danger" role="alert" data-testid="mcp-sign-in-failed">{signIn.finishFailure}</Notice>}
            </DialogBody>
            <DialogFooter>
              <DialogClose asChild><Button type="button" variant="outline" className={FIELD_CLASS}>{CANCEL}</Button></DialogClose>
              <Button type="submit" disabled={signIn.finishing || pasted.trim() === ""} className={FIELD_CLASS} data-testid="mcp-sign-in-finish">{signIn.finishing ? FINISHING : FINISH}</Button>
            </DialogFooter>
          </DialogForm>
        )}
      </DialogContent>
    </Dialog>
  )
}
