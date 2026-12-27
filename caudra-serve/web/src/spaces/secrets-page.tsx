import { useEffect, useState } from "react"
import { GlobeIcon } from "lucide-react"

import { browserFor } from "#web/browser/discovery"
import { RowMenu } from "#web/components/surfaces/list-card"
import { EnvState, Section, secretItem, secretRows, SecretsSection, useSessionHomes, type SecretRow } from "#web/env/env-sections"
import { PageHeader } from "#web/fleet/layout"
import { ItemPlace, PageFoot, ScopedPage, useHeld, useItemMenu, useSpacesOf } from "#web/spaces/page-scope"
import { LoadFailed } from "#web/spaces/parts"
import { pageNamed } from "#web/spaces/space-pages"
import { LOADING_PROFILES, LOADING_SECRETS, NO_PROFILES, PROFILES_DETAIL, PROFILES_FAILED } from "@/env/text"
import { useNodeEnv } from "@/headless/use-node-env"
import { SELF_NODE } from "@/lib/node"
import { KIND_NAMES, moreFor } from "@/spaces/text"
import { useApp } from "@/store"

const { label: TITLE } = pageNamed("secrets")
/** The profiles are those of the machine, which the client of any project lists. */
const ANY_PROJECT = ""
const NO_SECRET_ROWS: SecretRow[] = []

interface Profiles {
  /** The name of each named profile, null until they are read. */
  names: string[] | null
  failed: boolean
  retry: () => void
}

/** The named browser profiles of the hub, read again once the spaces hold others. */
function useBrowserProfiles(): Profiles {
  const held = useApp((state) => state.spaceItems?.items.filter(({ kind }) => kind === "browser_profile").map(({ item }) => item).join())
  const [names, setNames] = useState<string[] | null>(null)
  const [failed, setFailed] = useState(false)
  const [attempt, setAttempt] = useState(0)
  useEffect(() => {
    let current = true
    browserFor(ANY_PROJECT, SELF_NODE).profiles().then(
      (profiles) => {
        if (!current) return
        setNames(profiles.map(({ name }) => name))
        setFailed(false)
      },
      () => { if (current) setFailed(true) },
    )
    return () => { current = false }
  }, [held, attempt])
  return { names, failed, retry: () => setAttempt(attempt + 1) }
}

function BrowserProfiles({ profiles: { names, failed, retry } }: { profiles: Profiles }) {
  const { pick, itemOf } = useHeld()
  const { actions, dialogs, keepFocus } = useItemMenu()
  const here = pick("browser_profile", names ?? [], (name) => name)
  return (
    <Section title={KIND_NAMES.browser_profile} detail={PROFILES_DETAIL} testId="browser-profiles" tabIndex={-1} onFocus={keepFocus}>
      {failed && <LoadFailed retry={retry} data-testid="browser-profiles-failed">{PROFILES_FAILED}</LoadFailed>}
      {names === null && !failed && <p role="status" className="text-sm text-muted-foreground">{LOADING_PROFILES}</p>}
      {names !== null && here.length === 0 && <p className="text-sm text-muted-foreground">{NO_PROFILES}</p>}
      {here.length > 0 && (
        <ul className="flex flex-col divide-y">
          {here.map((name) => {
            const label = itemOf("browser_profile", name)?.name ?? name
            const offered = actions("browser_profile", name)
            return (
              <li key={name} className="flex items-center gap-x-3 py-2.5" data-testid="browser-profile" data-name={name}>
                <GlobeIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
                <span className="flex min-w-0 flex-1 flex-wrap items-center gap-x-3 gap-y-1">
                  <span className="text-sm wrap-anywhere">{label}</span>
                  <ItemPlace kind="browser_profile" id={name} />
                </span>
                {offered.length > 0 && <RowMenu label={moreFor(label)} actions={offered} testId="browser-profile-menu" />}
              </li>
            )
          })}
        </ul>
      )}
      {dialogs}
    </Section>
  )
}

function SecretsFoot({ rows, profiles }: { rows: SecretRow[]; profiles: string[] }) {
  const homes = useSessionHomes(rows)
  const saved = useSpacesOf("secret", rows.filter(({ session }) => session === undefined).map(secretItem))
  const ofProfiles = useSpacesOf("browser_profile", profiles)
  const ofSessions = rows.flatMap(({ session }) => (session ? [homes[session.id]] : [])).map((home) => (home ? [home] : []))
  return <PageFoot rows={[...saved, ...ofSessions, ...ofProfiles]} />
}

/** The secrets and the browser profiles of a space, which both hold sign-ins. */
export function SecretsPage() {
  const env = useNodeEnv(SELF_NODE)
  const profiles = useBrowserProfiles()
  const revision = useApp((state) => state.spaces?.revision)
  const { view, reread } = env
  // The secrets of a deleted space move to another one, which changes no environment.
  useEffect(() => reread(), [revision, reread])
  return (
    <ScopedPage id="secrets">
      <div className="flex flex-col gap-4" data-testid="secrets-page">
        <PageHeader title={TITLE} topic="hub-env" />
        <div className="flex flex-col gap-6">
          <EnvState env={env} loading={LOADING_SECRETS}>{(report) => <SecretsSection env={env} node={SELF_NODE} rows={secretRows(report)} />}</EnvState>
          <BrowserProfiles profiles={profiles} />
        </div>
        {view.state !== "loading" && (profiles.names !== null || profiles.failed) && <SecretsFoot rows={view.state === "ready" ? secretRows(view.reply) : NO_SECRET_ROWS} profiles={profiles.names ?? []} />}
      </div>
    </ScopedPage>
  )
}
