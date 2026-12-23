import { useEffect, useId, useState, type FormEvent, type ReactElement, type ReactNode } from "react"
import { ExternalLinkIcon, KeyRoundIcon, LoaderCircleIcon, LogInIcon, SearchIcon } from "lucide-react"

import { CopyValue } from "#web/components/surfaces/copy-value"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle, DialogTrigger } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { DialogHelpTitle } from "#web/docs/help-button"
import { useHubLogin, useLoginChoices } from "@/headless/use-hub-provider-accounts"
import { useApp } from "@/store"
import type { Login, LoginChoice, LoginMethod, StoredAccount } from "@/hub-provider-accounts/api"
import { apiKeyHint, enterpriseHostProblem, KEY_OPTIONAL, LOGIN_ENDED, matchingChoices, METHOD_LABELS, SIGN_IN_AGAIN, signInAgainDetail, signInAgainTitle, signedInAgainAs, SOURCE_LABELS } from "@/hub-provider-accounts/text"

export const SIGN_IN = "Sign in"
export const SIGN_IN_TITLE = "Add account"
export const SEARCH_PROVIDERS = "Search providers"
export const PROVIDERS_LABEL = "Providers"
export const NO_MATCH = "No provider matches."
export const LOADING_CHOICES = "Loading providers…"
export const ENTERPRISE_TITLE = "Sign in to GitHub Enterprise"
export const ENTERPRISE_DETAIL = "Copilot signs in at your company's GitHub Enterprise host, which shows a code to approve."
export const ENTERPRISE_HOST_LABEL = "Enterprise host"
export const ENTERPRISE_HOST_PLACEHOLDER = "company.ghe.com"
export const ENTERPRISE_HOST_HINT = "The host name alone, such as company or company.ghe.com."
export const CONTINUE = "Continue"
export const LOGIN_DETAIL = "This server saves the account. The nodes you choose borrow it while they are linked and never write it to disk."
export const STARTING_LOGIN = "Starting the login…"
export const WAITING_FOR_PROVIDER = "Waiting for the provider to confirm…"
export const ACCEPT_NOTICE = "Accept and continue"
export const START_AGAIN = "Start again"
export const CHOOSE_METHOD = "Choose how to sign in."
export const signedInAs = (providerAccount: string) => `Signed in. The hub saved the account as ${providerAccount}.`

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
        {challenge.kind === "api_key" && <span className="text-xs text-muted-foreground">{apiKeyHint(challenge.env_hint)}</span>}
      </label>
      {login.problem && <Notice tone="danger" role="alert" data-testid="login-problem">{login.problem.error}</Notice>}
      <Button type="submit" disabled={answering || value.trim() === ""} className="self-start pointer-coarse:min-h-11" data-testid="login-submit">
        {SIGN_IN}
      </Button>
    </form>
  )
}

/** Every provider the hub may sign in to, filtered by what the user types, built-in ones first as the hub lists them. */
function ProviderPicker({ open, choose }: { open: boolean; choose: (choice: LoginChoice, method: LoginMethod) => void }) {
  const id = useId()
  const [query, setQuery] = useState("")
  const { choices, failure } = useLoginChoices(open)
  if (failure !== null) return <Notice tone="danger" role="alert" data-testid="login-choices-failed">{failure}</Notice>
  if (choices === null) return <p role="status" className="text-muted-foreground">{LOADING_CHOICES}</p>
  const shown = matchingChoices(choices, query)
  return (
    <div className="flex min-h-0 flex-col gap-2">
      <label htmlFor={`${id}-search`} className="sr-only">{SEARCH_PROVIDERS}</label>
      <div className="relative">
        <SearchIcon aria-hidden className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
        <Input
          id={`${id}-search`}
          type="search"
          autoComplete="off"
          spellCheck={false}
          placeholder={SEARCH_PROVIDERS}
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          className="pl-8 pointer-coarse:min-h-11"
          data-testid="login-search"
        />
      </div>
      {shown.length === 0 && <p className="py-2 text-sm text-muted-foreground" data-testid="login-no-match">{NO_MATCH}</p>}
      <ul className="-mx-1 flex max-h-80 flex-col overflow-y-auto px-1" aria-label={PROVIDERS_LABEL} data-testid="login-choices">
        {shown.map((choice) => (
          <li key={choice.provider} className="flex flex-wrap items-center gap-x-2 gap-y-1 border-b py-2 last:border-b-0" data-testid="login-choice">
            <span className="flex min-w-0 flex-1 flex-col">
              <span className="truncate font-medium">{choice.name}</span>
              <span className="flex flex-wrap items-center gap-x-1.5 text-xs text-muted-foreground">
                <span className="font-mono">{choice.provider}</span>
                {choice.source !== "built_in" && <span>· {SOURCE_LABELS[choice.source]}</span>}
                {choice.key_optional && <span>· {KEY_OPTIONAL}</span>}
              </span>
            </span>
            <span className="flex gap-1.5">
              {choice.methods.map((method) => (
                <Button key={method} size="sm" variant="outline" className="pointer-coarse:min-h-11" aria-label={`${choice.name} ${METHOD_LABELS[method]}`} onClick={() => choose(choice, method)} data-testid={`login-${choice.provider}-${method}`}>
                  {METHOD_LABELS[method]}
                </Button>
              ))}
            </span>
          </li>
        ))}
      </ul>
    </div>
  )
}

/** Asks for the GitHub Enterprise host a login signs in at, and checks it before the login begins. */
function HostForm({ begin }: { begin: (host: string) => void }) {
  const id = useId()
  const [host, setHost] = useState("")
  const [checked, setChecked] = useState(false)
  const problem = enterpriseHostProblem(host)
  const submit = (event: FormEvent) => {
    event.preventDefault()
    setChecked(true)
    if (problem === null) begin(host.trim())
  }
  return (
    <form className="flex flex-col gap-3" onSubmit={submit} noValidate data-testid="login-host-form">
      <label className="flex flex-col gap-1 text-sm" htmlFor={`${id}-host`}>
        <span className="font-medium">{ENTERPRISE_HOST_LABEL}</span>
        <Input
          id={`${id}-host`}
          autoComplete="off"
          spellCheck={false}
          autoCapitalize="none"
          inputMode="url"
          placeholder={ENTERPRISE_HOST_PLACEHOLDER}
          value={host}
          aria-invalid={checked && problem !== null}
          aria-describedby={`${id}-host-hint`}
          onChange={(event) => setHost(event.target.value)}
          className="pointer-coarse:min-h-11"
          data-testid="login-host"
        />
        <span id={`${id}-host-hint`} className={checked && problem !== null ? "text-xs text-destructive" : "text-xs text-muted-foreground"} data-testid="login-host-hint">
          {checked && problem !== null ? problem : ENTERPRISE_HOST_HINT}
        </span>
      </label>
      <Button type="submit" className="self-start pointer-coarse:min-h-11" data-testid="login-host-submit">{CONTINUE}</Button>
    </form>
  )
}

type HubLogin = ReturnType<typeof useHubLogin>

/** The steps of a login once its provider is known, inside an open dialog. `onSigned` hears it succeed. */
function LoginSteps({ login: { shown, answering, begin, choose, answer, restart }, open, header, name, signedIn, onSigned, onDone }: { login: HubLogin; open: boolean; header: ReactNode; name: string | undefined; signedIn: (account: string) => string; onSigned?: () => void; onDone: () => void }) {
  const done = shown.step === "login" && shown.login.state === "done"
  const refreshSetup = useApp(state => state.refreshSetup)
  useEffect(() => {
    if (done) {
      void refreshSetup()
      onSigned?.()
    }
  }, [done, onSigned, refreshSetup])
  return (
    <>
      {header}
      <DialogBody className="flex flex-col gap-3">
        {shown.step === "choosing" && <ProviderPicker open={open} choose={choose} />}
        {shown.step === "method" && (
          <>
            <p>{CHOOSE_METHOD}</p>
            <div className="flex flex-wrap gap-2" data-testid="login-methods">
              {shown.methods.map((method) => (
                <Button key={method} variant="outline" className="pointer-coarse:min-h-11" onClick={() => choose(shown.choice, method)} data-testid={`login-method-${method}`}>{METHOD_LABELS[method]}</Button>
              ))}
            </div>
          </>
        )}
        {shown.step === "host" && <HostForm begin={(host) => void begin(shown.provider, shown.method, false, host)} />}
        {shown.step === "starting" && <p role="status" className="text-muted-foreground">{STARTING_LOGIN}</p>}
        {shown.step === "notice" && (
          <>
            <p className="whitespace-pre-wrap text-sm" data-testid="login-notice">{shown.notice}</p>
            <Button className="self-start pointer-coarse:min-h-11" onClick={() => void begin(shown.provider, shown.method, true, shown.host)} data-testid="login-accept-notice">{ACCEPT_NOTICE}</Button>
          </>
        )}
        {shown.step === "refused" && <Notice tone="danger" role="alert" data-testid="login-refused">{shown.message}</Notice>}
        {shown.step === "login" && (
          <>
            <p className="font-medium">{name ?? shown.login.provider}</p>
            {done && <p role="status" data-testid="login-done">{signedIn(shown.login.provider_account ?? shown.login.provider)}</p>}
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
            <Button onClick={onDone} data-testid="login-close">Done</Button>
          ) : (
            <Button variant="outline" onClick={restart} data-testid="login-restart">{START_AGAIN}</Button>
          )}
        </DialogFooter>
      )}
    </>
  )
}

/** Signs the hub in to a provider account from the browser. Closing it cancels a login still waiting. */
export function HubLoginDialog({ onSigned, trigger }: { onSigned?: () => void; trigger?: ReactElement }) {
  const [open, setOpen] = useState(false)
  const [chosen, setChosen] = useState<LoginChoice | null>(null)
  const login = useHubLogin()
  const { shown } = login
  const choose = (choice: LoginChoice, method: LoginMethod) => {
    setChosen(choice)
    login.choose(choice, method)
  }
  const openChange = (next: boolean) => {
    setOpen(next)
    if (!next) login.close()
  }
  const header = (
    <DialogHeader>
      {shown.step === "choosing" && <DialogHelpTitle topic="hub-sign-in">{SIGN_IN_TITLE}</DialogHelpTitle>}
      {shown.step === "host" && <DialogHelpTitle topic="hub-sign-in-enterprise">{ENTERPRISE_TITLE}</DialogHelpTitle>}
      {shown.step !== "choosing" && shown.step !== "host" && <DialogTitle>{SIGN_IN_TITLE}</DialogTitle>}
      <DialogDescription>{shown.step === "host" ? ENTERPRISE_DETAIL : LOGIN_DETAIL}</DialogDescription>
    </DialogHeader>
  )
  return (
    <Dialog open={open} onOpenChange={openChange}>
      <DialogTrigger asChild>
        {trigger ?? <Button size="sm" data-testid="hub-sign-in">
          <LogInIcon />
          {SIGN_IN}
        </Button>}
      </DialogTrigger>
      <DialogContent className="sm:max-w-md" data-testid="hub-login">
        <LoginSteps login={{ ...login, choose }} open={open} header={header} name={chosen?.name} signedIn={signedInAs} onSigned={onSigned} onDone={() => openChange(false)} />
      </DialogContent>
    </Dialog>
  )
}

/** Signs in to `account` again on the machine that stores it, which replaces its saved sign-in and no other. `next`
 * says what to do once it is done. */
export function SignInAgainDialog({ account, prominent = false, next, onSigned }: { account: StoredAccount; prominent?: boolean; next?: string; onSigned?: () => void }) {
  const [open, setOpen] = useState(false)
  const login = useHubLogin(account)
  const openChange = (opening: boolean) => {
    setOpen(opening)
    if (opening) login.restart()
    else login.close()
  }
  const header = (
    <DialogHeader>
      <DialogHelpTitle topic="hub-sign-in-again">{signInAgainTitle(account.account)}</DialogHelpTitle>
      <DialogDescription>{login.shown.step === "host" ? ENTERPRISE_DETAIL : signInAgainDetail(account.account)}</DialogDescription>
    </DialogHeader>
  )
  return (
    <Dialog open={open} onOpenChange={openChange}>
      <DialogTrigger asChild>
        <Button size="sm" variant={prominent ? "default" : "outline"} className="pointer-coarse:min-h-11" data-testid="sign-in-again">
          <LogInIcon />
          {SIGN_IN_AGAIN}
        </Button>
      </DialogTrigger>
      <DialogContent className="sm:max-w-md" data-testid="hub-login">
        <LoginSteps login={login} open={open} header={header} name={login.providerName} signedIn={(name) => [signedInAgainAs(name), next].filter(Boolean).join(" ")} onSigned={onSigned} onDone={() => openChange(false)} />
      </DialogContent>
    </Dialog>
  )
}
