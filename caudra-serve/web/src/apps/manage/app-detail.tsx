import { lazy, Suspense, useState } from "react"
import { Link, useNavigate } from "@tanstack/react-router"
import { AppWindowIcon, ArrowLeftIcon, ExternalLinkIcon, MessageSquarePlusIcon, Trash2Icon } from "lucide-react"
import { toast } from "sonner"

import { RevisionChanged, type AppBinding, type AppDetail, type RunStatus } from "@/apps/api"
import { boundText, grantText, MCP_SERVICE, RUN_STATUS, shortDigest } from "@/apps/text"
import { byteSize } from "@/chat/tools/output"
import { useAppDetail, useAppRuns } from "@/headless/use-apps"
import { errorMessage } from "@/lib/error-message"
import { randomId } from "@/lib/random-id"
import { MCP_SERVERS } from "@/mcp-servers/text"
import { useApp } from "@/store"
import { appPageHref } from "#web/apps/app-view"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { DetailList, DetailRow, DetailSection } from "#web/components/surfaces/details"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Progress } from "#web/components/ui/progress"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "#web/components/ui/tabs"
import { PageHeader } from "#web/fleet/layout"
import { useAppParam, useLeaveFleet } from "#web/router"
import { ItemPlace } from "#web/spaces/page-scope"
import { usePageAddress } from "#web/spaces/space-pages"
import { APP_TABS, useAppAddress, type AppTab } from "./address"
import { useOpenAppTab } from "./apps-page"
import { HealthPill, OPEN_INTEGRATIONS, ReasonList, When } from "./parts"
import { RevisionsSection } from "./revisions"
import { RunSheet, RunsSection, type RunsFeed } from "./runs"
import { TriggersSection } from "./triggers"
import { ToolsSection } from "./tools"

const SourceSection = lazy(() => import("./source"))

export const ALL_APPS = "Apps"
export const OPEN_UI = "Open UI"
export const OPEN_IN_BROWSER_TAB = "Open in new browser tab"
export const EDIT_IN_SESSION = "Edit in a session"
export const UNINSTALL = "Uninstall"
export const UNINSTALL_DETAIL =
  "This deletes every revision of the app, its state, run log, trigger history, and paused triggers. It also deletes the bindings of its roles to your connections, and every Always allow answer for its tools. Your connections and the sessions the app commissioned stay. You cannot undo this."
export const NOTHING_NEEDS_ATTENTION = "Nothing needs attention."
export const NO_CONNECTIONS = "This app uses no connections."
export const LOADING_APP = "Loading app…"
export const OPEN_MCP_SERVERS = `Open ${MCP_SERVERS}`
export const UNINSTALL_MOVED = "The app changed since this page read it. Check it again before you uninstall it."
const BINDING_STATUS: Record<AppBinding["status"], { label: string; tone: PillTone }> = {
  connected: { label: "Connected", tone: "ok" },
  missing: { label: "Removed", tone: "error" },
  other_user: { label: "Signed in as someone else", tone: "error" },
  outdated: { label: "Bound for another revision", tone: "warn" },
  disabled: { label: "Server disabled", tone: "error" },
  changed: { label: "Server changed since granted", tone: "error" },
  unknown: { label: "Unknown", tone: "muted" },
}
const COUNTED: RunStatus[] = ["completed", "failed", "refused", "started"]
const TAB_NAMES: Record<AppTab, string> = { overview: "Overview", triggers: "Triggers", runs: "Runs", tools: "Tools", revisions: "Revisions", source: "Source" }

export function noApp(name: string): string {
  return `No app named ${name} is installed.`
}

export function editPrompt(name: string): string {
  return `Check out the app ${name} with apps.checkout and change it so that `
}

export function uninstallTitle(name: string): string {
  return `Uninstall ${name}?`
}

function recentRuns(feed: RunsFeed): string {
  const counts = COUNTED.map((status) => [status, feed.items.filter((run) => run.status === status).length] as const).filter(([, count]) => count > 0)
  return `Last ${feed.items.length} runs: ${counts.map(([status, count]) => `${count} ${RUN_STATUS[status].label.toLowerCase()}`).join(", ")}`
}

function Connections({ bindings }: { bindings: AppBinding[] }) {
  if (bindings.length === 0) return <p className="text-xs text-muted-foreground">{NO_CONNECTIONS}</p>
  return (
    <ul className="flex flex-col gap-1.5" data-testid="app-connections">
      {bindings.map((binding) => {
        const { label, tone } = BINDING_STATUS[binding.status]
        return (
          <li key={binding.role} className="flex flex-wrap items-center gap-x-2 gap-y-1 rounded-lg border px-3 py-2 text-sm" data-testid="app-connection" data-status={binding.status}>
            <span className="font-medium">{binding.role}</span>
            <span className="text-muted-foreground">
              {boundText(binding)}
            </span>
            {binding.service === MCP_SERVICE && <span className="text-xs text-muted-foreground">{grantText(binding)}</span>}
            <StatusPill size="sm" tone={tone} label={label} />
            {binding.status !== "connected" && binding.status !== "unknown" && (
              <Link
                to={binding.service === MCP_SERVICE ? "/hub/mcp" : "/hub/integrations"}
                className="ml-auto text-xs underline underline-offset-2 hover:no-underline pointer-coarse:py-2"
                data-testid="app-connection-fix"
              >
                {binding.service === MCP_SERVICE ? OPEN_MCP_SERVERS : OPEN_INTEGRATIONS}
              </Link>
            )}
          </li>
        )
      })}
    </ul>
  )
}

function Overview({ detail, runs, dismiss }: { detail: AppDetail; runs: RunsFeed; dismiss: (run: string) => void }) {
  const share = detail.state.limit > 0 ? (detail.state.bytes / detail.state.limit) * 100 : 0
  return (
    <div className="flex flex-col gap-5" data-testid="app-overview">
      <DetailSection title="Health">
        {detail.reasons.length === 0 ? <p className="text-sm text-muted-foreground">{NOTHING_NEEDS_ATTENTION}</p> : <ReasonList reasons={detail.reasons} dismiss={dismiss} />}
      </DetailSection>
      <DetailSection title="Connections">
        <Connections bindings={detail.bindings} />
      </DetailSection>
      <DetailSection title="State">
        <Progress value={Math.min(share, 100)} aria-label="State used" />
        <p className="text-xs text-muted-foreground" data-testid="app-state">
          {byteSize(detail.state.bytes)} of {byteSize(detail.state.limit)}
        </p>
      </DetailSection>
      <DetailSection title="Runs" help={{ topic: "app-runs" }}>
        <DetailList>
          {detail.running && (
            <DetailRow name="Running">
              {detail.running.tool}, started <When at={detail.running.started_at} />
            </DetailRow>
          )}
          {detail.last_run && (
            <DetailRow name="Last finished">
              {detail.last_run.tool}, {RUN_STATUS[detail.last_run.status].label.toLowerCase()} <When at={detail.last_run.finished_at ?? detail.last_run.started_at} />
            </DetailRow>
          )}
          {runs.items.length > 0 && <DetailRow name="Recent">{recentRuns(runs)}</DetailRow>}
        </DetailList>
      </DetailSection>
    </div>
  )
}

function Actions({ detail, uninstall }: { detail: AppDetail; uninstall: (revision: string) => void }) {
  const openTab = useOpenAppTab()
  const [asked, setAsked] = useState<string | null>(null)
  const open = useApp((state) => state.openCenterTab)
  const leave = useLeaveFleet()
  const edit = () => {
    open({ kind: "chat-new", nonce: randomId(), prompt: editPrompt(detail.name) }, { focus: true })
    leave()
  }
  return (
    <div className="flex flex-wrap items-center justify-end gap-2" data-testid="app-actions">
      <ConfirmAction
        title={uninstallTitle(detail.name)}
        detail={UNINSTALL_DETAIL}
        confirm={UNINSTALL}
        open={asked !== null}
        onOpenChange={(open) => setAsked(open ? detail.revision : null)}
        onConfirm={() => asked !== null && uninstall(asked)}
        testId="app-uninstall-confirm"
      >
        <Button size="sm" variant="ghost" className="text-destructive pointer-coarse:min-h-11" data-testid="app-uninstall">
          <Trash2Icon aria-hidden />
          {UNINSTALL}
        </Button>
      </ConfirmAction>
      <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={edit} data-testid="app-edit">
        <MessageSquarePlusIcon aria-hidden />
        {EDIT_IN_SESSION}
      </Button>
      {detail.ui && (
        <>
          <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" asChild>
            <a href={appPageHref(detail.name)} target="_blank" rel="noopener noreferrer">
              <ExternalLinkIcon aria-hidden />
              {OPEN_IN_BROWSER_TAB}
            </a>
          </Button>
          <Button size="sm" className="pointer-coarse:min-h-11" onClick={() => openTab(detail.name)} data-testid="app-open">
            <AppWindowIcon />{OPEN_UI}
          </Button>
        </>
      )}
    </div>
  )
}

function Detail({ detail, runs, reload, setPaused }: { detail: AppDetail; runs: RunsFeed; reload: () => void; setPaused: (paused: boolean, trigger?: string) => Promise<void> }) {
  const api = useApp((state) => state.appsApi)
  const refreshApps = useApp((state) => state.refreshApps)
  const navigate = useNavigate()
  const back = usePageAddress("apps")
  const [address, setAddress] = useAppAddress()
  const [run, setRun] = useState<string | null>(null)
  const uninstall = (revision: string) =>
    void api.uninstall(detail.name, revision).then(
      () => {
        void refreshApps()
        void navigate({ to: back })
      },
      (error: unknown) => {
        toast.error(error instanceof RevisionChanged ? UNINSTALL_MOVED : errorMessage(error))
        reload()
      }
    )
  const dismiss = (run: string) =>
    void api.dismissRun(detail.name, run).then(reload, (error: unknown) => {
      toast.error(errorMessage(error))
      reload()
    })
  return (
    <>
      <PageHeader title={detail.name} topic="apps-page" description={detail.description} actions={<Actions detail={detail} uninstall={uninstall} />} />
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
        <HealthPill health={detail.health} reasons={detail.reasons} />
        <ItemPlace kind="app" id={detail.name} />
        <span>
          Revision <code title={detail.revision}>{shortDigest(detail.revision)}</code>, active since <When at={detail.activated_at} />
        </span>
      </div>
      <Tabs value={address.tab ?? "overview"} onValueChange={(tab) => setAddress({ tab: tab === "overview" ? undefined : (tab as AppTab) })}>
        <TabsList className="max-w-full justify-start overflow-x-auto pointer-coarse:h-11">
          {APP_TABS.map((tab) => (
            <TabsTrigger key={tab} value={tab}>
              {TAB_NAMES[tab]}
            </TabsTrigger>
          ))}
        </TabsList>
        <TabsContent value="overview" className="pt-2">
          <Overview detail={detail} runs={runs} dismiss={dismiss} />
        </TabsContent>
        <TabsContent value="triggers" className="pt-2">
          <TriggersSection app={detail.name} triggers={detail.triggers} setPaused={setPaused} openRun={setRun} />
        </TabsContent>
        <TabsContent value="runs" className="pt-2">
          <RunsSection feed={runs} openRun={setRun} />
        </TabsContent>
        <TabsContent value="tools" className="pt-2">
          <ToolsSection app={detail.name} revision={detail.revision} tools={detail.tools} changed={reload} />
        </TabsContent>
        <TabsContent value="revisions" className="pt-2">
          <RevisionsSection
            key={detail.revision}
            app={detail.name}
            active={detail.revision}
            revisions={detail.revisions}
            done={reload}
            showSource={(revision) => setAddress({ tab: "source", revision: revision === detail.revision ? undefined : revision, file: undefined })}
          />
        </TabsContent>
        <TabsContent value="source" className="pt-2">
          <Suspense fallback={null}>
            <SourceSection app={detail.name} revisions={detail.revisions} active={detail.revision} address={address} show={setAddress} />
          </Suspense>
        </TabsContent>
      </Tabs>
      <RunSheet app={detail.name} run={run} close={() => setRun(null)} />
    </>
  )
}

/** App `name`'s own page: how it is doing and why, its triggers, runs, tools, revisions and source, and what the user
 * changes from here. The address names the tab it shows. It reads the app again as the server says it moved. */
export function AppDetailPage({ name }: { name: string }) {
  const { view, reload, setPaused } = useAppDetail(name)
  const runs = useAppRuns(name)
  const back = usePageAddress("apps")
  return (
    <>
      <Link to={back} className="flex items-center gap-1 self-start text-sm text-muted-foreground hover:text-foreground pointer-coarse:min-h-11" data-testid="all-apps">
        <ArrowLeftIcon aria-hidden className="size-4" />
        {ALL_APPS}
      </Link>
      {view.state === "loading" && <p role="status" className="text-sm text-muted-foreground">{LOADING_APP}</p>}
      {view.state === "missing" && <EmptyState data-testid="app-missing">{noApp(name)}</EmptyState>}
      {view.state === "failed" && <Notice tone="danger" role="alert">{view.message}</Notice>}
      {view.state === "ready" && <Detail detail={view.detail} runs={runs} reload={reload} setPaused={setPaused} />}
    </>
  )
}

export function AppDetailRoute() {
  const name = useAppParam() ?? ""
  return <AppDetailPage key={name} name={name} />
}
