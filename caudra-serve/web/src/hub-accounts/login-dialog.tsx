import { useEffect, useId, useState, type FormEvent } from "react"
import { ExternalLinkIcon, KeyRoundIcon, LoaderCircleIcon, LogInIcon } from "lucide-react"

import { CopyValue } from "#web/components/surfaces/copy-value"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle, DialogTrigger } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { DialogHelpTitle } from "#web/docs/help-button"
import { useHubLogin } from "@/headless/use-hub-accounts"
import type { Login } from "@/hub-accounts/api"
import { LOGIN_ENDED, LOGIN_PROVIDERS, METHOD_LABELS, providerName } from "@/hub-accounts/text"

export const SIGN_IN = "Sign in"
export const SIGN_IN_TITLE = "Sign in to an account"
export const LOGIN_DETAIL = "This server saves the account. The nodes you choose borrow it while they are linked and never write it to disk."
export const STARTING_LOGIN = "Starting the login…"
export const WAITING_FOR_PROVIDER = "Waiting for the provider to confirm…"
export const ACCEPT_NOTICE = "Accept and continue"
export const START_AGAIN = "Start again"
export const signedInAs = (account: string) => `Signed in. The hub saved the account as ${account}.`

function AnswerForm({ login, answering, answer }: { login: Login; answering: boolean; answer: (given: { pasted: string } | { api_key: string }) => void }) {
  const id = useId()
  const [value, setValue] = useState("")
  const { challenge } = login
  if (challenge.kind === "device_code") {
    return (
      <div className="flex flex-col gap-3">
        <a className="inline-flex items-center gap-1 text-sm text-primary underline-offset-2 hover:underline" href={challenge.verification_uri} target="_blank" rel="noreferrer">
          Open the provider's sign-in page
          <ExternalLinkIcon aria-hidden className="size-3.5" />
        </a>
        <CopyValue value={challenge.user_code} what="Code" label="Copy code" icon={KeyRoundIcon} testId="login-user-code" />
        <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
          <LoaderCircleIcon aria-hidden className="size-4 animate-spin motion-reduce:animate-none" />
          {WAITING_FOR_PROVIDER}
        </p>
      </div>
    )
  }
  const pasting = challenge.kind === "paste"
  const submit = (event: FormEvent) => {
    event.preventDefault()
    answer(pasting ? { pasted: value } : { api_key: value })
    setValue("")
  }
  return (
    <form className="flex flex-col gap-3" onSubmit={submit} data-testid="login-answer">
      {pasting && (
        <a className="inline-flex items-center gap-1 text-sm text-primary underline-offset-2 hover:underline" href={challenge.authorize_url} target="_blank" rel="noreferrer">
          Open the provider's sign-in page
          <ExternalLinkIcon aria-hidden className="size-3.5" />
        </a>
      )}
      <label className="flex flex-col gap-1 text-sm" htmlFor={`${id}-answer`}>
        <span className="font-medium">{pasting ? "Code the provider shows" : "API key"}</span>
        <Input
          id={`${id}-answer`}
          type={pasting ? "text" : "password"}
          autoComplete="off"
          spellCheck={false}
          value={value}
          onChange={(event) => setValue(event.target.value)}
          className="pointer-coarse:min-h-11"
          data-testid="login-secret"
        />
        {challenge.kind === "api_key" && <span className="text-xs text-muted-foreground">The key the provider's {challenge.env_hint} variable would hold.</span>}
      </label>
      {login.problem && <Notice tone="danger" role="alert" data-testid="login-problem">{login.problem.error}</Notice>}
      <Button type="submit" disabled={answering || value.trim() === ""} className="self-start pointer-coarse:min-h-11" data-testid="login-submit">
        {SIGN_IN}
      </Button>
    </form>
  )
}

/** Signs the hub in to a provider account from the browser. Closing it cancels a login still waiting. */
export function HubLoginDialog({ onSigned }: { onSigned: () => void }) {
  const [open, setOpen] = useState(false)
  const { shown, answering, begin, answer, restart } = useHubLogin()
  const done = shown.step === "login" && shown.login.state === "done"
  useEffect(() => {
    if (done) onSigned()
  }, [done, onSigned])
  const openChange = (next: boolean) => {
    setOpen(next)
    if (!next) restart()
  }
  return (
    <Dialog open={open} onOpenChange={openChange}>
      <DialogTrigger asChild>
        <Button data-testid="hub-sign-in">
          <LogInIcon />
          {SIGN_IN}
        </Button>
      </DialogTrigger>
      <DialogContent className="sm:max-w-md" data-testid="hub-login">
        <DialogHeader>
          {shown.step === "choosing" ? <DialogHelpTitle topic="hub-sign-in">{SIGN_IN_TITLE}</DialogHelpTitle> : <DialogTitle>{SIGN_IN_TITLE}</DialogTitle>}
          <DialogDescription>{LOGIN_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-3">
          {shown.step === "choosing" && (
            <ul className="flex flex-col gap-2">
              {LOGIN_PROVIDERS.map(({ provider, name, methods }) => (
                <li key={provider} className="flex flex-wrap items-center gap-2">
                  <span className="min-w-28 font-medium">{name}</span>
                  {methods.map((method) => (
                    <Button key={method} size="sm" variant="outline" className="pointer-coarse:min-h-11" aria-label={`${name} ${METHOD_LABELS[method]}`} onClick={() => void begin(provider, method)} data-testid={`login-${provider}-${method}`}>
                      {METHOD_LABELS[method]}
                    </Button>
                  ))}
                </li>
              ))}
            </ul>
          )}
          {shown.step === "starting" && <p role="status" className="text-muted-foreground">{STARTING_LOGIN}</p>}
          {shown.step === "notice" && (
            <>
              <p className="whitespace-pre-wrap text-sm" data-testid="login-notice">{shown.notice}</p>
              <Button className="self-start pointer-coarse:min-h-11" onClick={() => void begin(shown.provider, shown.method, true)} data-testid="login-accept-notice">{ACCEPT_NOTICE}</Button>
            </>
          )}
          {shown.step === "refused" && <Notice tone="danger" role="alert" data-testid="login-refused">{shown.message}</Notice>}
          {shown.step === "login" && (
            <>
              <p className="font-medium">{providerName(shown.login.provider)}</p>
              {done && <p role="status" data-testid="login-done">{signedInAs(shown.login.account ?? shown.login.provider)}</p>}
              {(shown.login.state === "pending" || shown.login.state === "in_progress") && <AnswerForm login={shown.login} answering={answering} answer={(given) => void answer(given)} />}
              {shown.login.state !== "done" && shown.login.state !== "pending" && shown.login.state !== "in_progress" && (
                <Notice tone="danger" role="alert" data-testid="login-ended">
                  {LOGIN_ENDED[shown.login.state]} {shown.login.problem?.error}
                </Notice>
              )}
            </>
          )}
        </DialogBody>
        {shown.step !== "choosing" && (
          <DialogFooter>
            {done ? (
              <Button onClick={() => openChange(false)} data-testid="login-close">Done</Button>
            ) : (
              <Button variant="outline" onClick={restart} data-testid="login-restart">{START_AGAIN}</Button>
            )}
          </DialogFooter>
        )}
      </DialogContent>
    </Dialog>
  )
}
