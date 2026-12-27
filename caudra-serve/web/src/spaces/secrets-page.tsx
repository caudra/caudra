import { useEffect, useState } from "react"
import { GlobeIcon } from "lucide-react"

import { RowMenu } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { EnvNotices, Section, secretRows, SecretsSection } from "#web/env/env-sections"
import { PageHeader } from "#web/fleet/layout"
import { ItemPlace, PageFoot, useHeld, useItemMenu } from "#web/spaces/page-scope"
import { pageNamed } from "#web/spaces/space-pages"
import { LOADING_ENV } from "@/env/text"
import { useNodeEnv } from "@/headless/use-node-env"
import { SELF_NODE } from "@/lib/node"
import { KIND_NAMES, moreFor } from "@/spaces/text"
import { useApp } from "@/store"

const { label: TITLE } = pageNamed("secrets")
const PROFILES_DETAIL = "Each one keeps its own sign-ins. Pick one in a browser tab."
const NO_PROFILES = "No browser profiles here."

/** The browser profiles of the page, by the name their items have. */
function BrowserProfiles() {
  const { shows, itemOf, view } = useHeld()
  const { actions, dialogs } = useItemMenu()
  const revision = useApp((state) => state.spaces?.revision)
  const [names, setNames] = useState<string[]>([])
  useEffect(() => {
    void window.fetch("/api/n/self/browser/profiles").then((answer) => answer.json()).then((profiles: { name: string }[]) => setNames(profiles.map(({ name }) => name)))
  }, [revision])
  const here = names.filter((name) => shows("browser_profile", name))
  return (
    <Section title={KIND_NAMES.browser_profile} detail={PROFILES_DETAIL} testId="browser-profiles">
      {here.length === 0 ? <p className="text-sm text-muted-foreground">{NO_PROFILES}</p> : (
        <ul className="flex flex-col divide-y">
          {here.map((name) => {
            const label = itemOf("browser_profile", name)?.name ?? name
            return (
              <li key={name} className="flex flex-wrap items-center gap-x-3 gap-y-1 py-2.5" data-testid="browser-profile" data-name={name}>
                <GlobeIcon aria-hidden className="size-4 text-muted-foreground" />
                <span className="text-sm">{label}</span>
                <ItemPlace kind="browser_profile" id={name} />
                {view !== null && <span className="ml-auto"><RowMenu label={moreFor(label)} actions={actions("browser_profile", name)} testId="browser-profile-menu" /></span>}
              </li>
            )
          })}
        </ul>
      )}
      {dialogs}
    </Section>
  )
}

/** The secrets and the browser profiles of a space, which both hold sign-ins. */
export function SecretsPage() {
  const env = useNodeEnv(SELF_NODE)
  const revision = useApp((state) => state.spaces?.revision)
  const { view, reread } = env
  // Sharing or moving a secret changes the spaces, not the environment.
  useEffect(() => reread(), [revision, reread])
  return (
    <div className="flex flex-col gap-4" data-testid="secrets-page">
      <PageHeader title={TITLE} topic="hub-env" />
      <EnvNotices env={env} />
      {view.state === "loading" && <p role="status" className="text-sm text-muted-foreground">{LOADING_ENV}</p>}
      {view.state === "failed" && <Notice tone="danger" role="alert">{view.message}</Notice>}
      {view.state === "ready" && (
        <div className="flex flex-col gap-6">
          <SecretsSection env={env} node={SELF_NODE} rows={secretRows(view.reply)} />
          <BrowserProfiles />
        </div>
      )}
      <PageFoot kinds={["secret", "browser_profile"]} />
    </div>
  )
}
