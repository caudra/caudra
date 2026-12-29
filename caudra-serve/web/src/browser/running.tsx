import { useEffect, useEffectEvent, useState } from "react"
import type { RunningBrowser } from "@/browser/schema"
import { formatBytes } from "@/lib/bytes"
import { errorMessage } from "@/lib/error-message"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import type { browserClient } from "./client"

export const RUNNING_BROWSERS = "Running browsers"
export const NO_BROWSERS = "No running browsers."
export const LISTING = "Listing browsers…"
export const STOP = "Stop"
export const STOP_BROWSER = "Stop browser"
const HELP = "The browsers Caudra runs on this machine. Each stops by itself after five minutes without use."
const STOP_HELP = "Cookies and logins stay. The next time a session or a browser tab needs this browser, it starts again."
/** The prefix of the profile each project has of its own. */
const OWN_PREFIX = "project-"

const tabsOf = (count: number) => (count === 1 ? "1 tab" : `${count} tabs`)
const openTabs = (browser: RunningBrowser) => browser.projects.reduce((total, project) => total + project.tabs, 0)

/** The projects by name for a project's own browser, else the named profile. */
function titleOf({ profile, projects }: RunningBrowser) {
  return profile.startsWith(OWN_PREFIX) ? projects.map((project) => project.name ?? project.id).join(", ") : profile
}

function detailsOf(browser: RunningBrowser) {
  const { profile, projects, memoryBytes } = browser
  const users = projects.map((project) => project.name ?? project.id).join(", ")
  return [
    profile.startsWith(OWN_PREFIX) ? "Project profile" : users,
    tabsOf(openTabs(browser)),
    memoryBytes !== null && formatBytes(memoryBytes),
  ].filter(Boolean).join(" · ")
}

/** Every browser Caudra runs on the machine, each with a way to stop it. */
export function RunningBrowsers({ client, close }: {
  client: Pick<ReturnType<typeof browserClient>, "running" | "stopBrowser">
  close: () => void
}) {
  const [browsers, setBrowsers] = useState<RunningBrowser[] | null>(null)
  const [stopping, setStopping] = useState<string | null>(null)
  const [refusal, setRefusal] = useState<string | null>(null)
  const list = async () => {
    try {
      setBrowsers(await client.running())
    } catch (error) {
      setRefusal(errorMessage(error))
    }
  }
  const opened = useEffectEvent(list)
  useEffect(() => void opened(), [])
  const stop = async (profile: string) => {
    setStopping(profile)
    setRefusal(null)
    try {
      await client.stopBrowser(profile)
    } catch (error) {
      setRefusal(errorMessage(error))
    }
    await list()
    setStopping(null)
  }
  return (
    <Dialog open onOpenChange={(open) => !open && close()}>
      <DialogContent className="browser-dialog" data-testid="running-browsers">
        <DialogHeader>
          <DialogTitle>{RUNNING_BROWSERS}</DialogTitle>
          <DialogDescription>{HELP}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          {refusal && <p role="alert" className="text-sm text-destructive">{refusal}</p>}
          {browsers === null ? (
            !refusal && <p role="status" className="text-sm text-muted-foreground">{LISTING}</p>
          ) : browsers.length === 0 ? (
            <p role="status" className="text-sm text-muted-foreground">{NO_BROWSERS}</p>
          ) : (
            <ul className="flex flex-col gap-2" aria-label={RUNNING_BROWSERS}>
              {browsers.map((browser) => {
                const title = titleOf(browser)
                const tabs = openTabs(browser)
                const button = (run?: () => void) => (
                  <Button type="button" size="sm" variant="outline" disabled={stopping !== null} aria-label={`${STOP} ${title}`} onClick={run}>
                    {stopping === browser.profile ? "Stopping…" : STOP}
                  </Button>
                )
                return (
                  <li key={browser.profile} className="flex items-center gap-2 text-sm">
                    <div className="min-w-0 flex-1">
                      <p className="truncate" title={title}>{title}</p>
                      <p className="truncate text-xs text-muted-foreground">{detailsOf(browser)}</p>
                    </div>
                    {tabs === 0 ? button(() => void stop(browser.profile)) : (
                      <ConfirmAction
                        title={`Stop the browser of ${title}?`}
                        detail={`This closes ${tabsOf(tabs)}, including any a session is using. ${STOP_HELP}`}
                        confirm={STOP_BROWSER}
                        onConfirm={() => void stop(browser.profile)}
                      >
                        {button()}
                      </ConfirmAction>
                    )}
                  </li>
                )
              })}
            </ul>
          )}
        </DialogBody>
      </DialogContent>
    </Dialog>
  )
}
