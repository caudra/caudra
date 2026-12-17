import { useCallback, useState, type ReactNode } from "react"
import { ActivityIndicator, Text, View } from "react-native"

import type { AppBinding, AppDetail, AppTool, AppTrigger } from "@/apps/api"
import { boundText, grantText, HEALTH, MCP_SERVICE, OCCURRENCE_STATUS, PRINCIPAL, reasonText, relativeTime, RUN_STATUS, scheduleText, shortDigest } from "@/apps/text"
import { byteSize } from "@/chat/tools/output"
import { useAppDetail, useAppRuns } from "@/headless/use-apps"
import { errorMessage } from "@/lib/error-message"
import type { PillTone } from "@/lib/state-tone"
import { useApp } from "@/store"
import { APP_CHANGED, ToolRunner, type ToolSelection } from "~/apps/tool-runner"
import { SheetContent, SheetFrame, SheetTitle } from "~/asks/controls"
import { Button } from "~/ui/button"
import { DetailRow } from "~/ui/detail-row"
import { icons } from "~/ui/icons"
import { Notice } from "~/ui/notice"
import { StatusPill } from "~/ui/status-pill"
import { Switch } from "~/ui/switch"

export const APP_ICON = icons.apps
export const LOADING_APP = "Loading app…"
export const RETRY = "Retry"
export const NOTHING_NEEDS_ATTENTION = "Nothing needs attention."
export const UI_ON_WEB = "This app has a UI. Open it from the web page."
export const NO_TOOLS = "This app has no tools."
export const NO_TRIGGERS = "This app has no triggers. Its tools run only when something calls them."
export const NO_CONNECTIONS = "This app uses no connections."
export const NO_RUNS_YET = "No runs yet."
export const PAUSE_ALL = "Pause all"
export const RESUME_ALL = "Resume all"
export const OLDER_RUNS = "Older runs"
export const READ_ONLY = "Read-only"
export const WRITES = "Writes"
export const DESTRUCTIVE = "Destructive"
export const WEBHOOK = "Webhook"
const HEALTH_TITLE = "Health"
const TOOLS = "Tools"
const TRIGGERS = "Triggers"
const CONNECTIONS = "Connections"
const RUNS = "Recent runs"
const ABOUT = "About"
const RUNNING = "Running"
const REVISION = "Revision"
const ACTIVE_SINCE = "Active since"
const REVISIONS = "Revisions"
const STATE = "State"
const BINDING_STATUS: Record<AppBinding["status"], { label: string; tone: PillTone }> = {
  connected: { label: "Connected", tone: "ok" },
  missing: { label: "Removed", tone: "error" },
  other_user: { label: "Signed in as someone else", tone: "error" },
  outdated: { label: "Bound for another revision", tone: "warn" },
  disabled: { label: "Server disabled", tone: "error" },
  changed: { label: "Server changed since granted", tone: "error" },
  unknown: { label: "Unknown", tone: "muted" },
}

export function noApp(name: string): string {
  return `No app named ${name} is installed.`
}

/** When `trigger` fires next, or since when it is paused. */
export function triggerWhen(trigger: AppTrigger, now = Date.now()): string | null {
  if (trigger.paused_at !== null) return `Paused ${relativeTime(trigger.paused_at, now)}`
  return trigger.next === null ? null : `Next ${relativeTime(trigger.next, now)}`
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <View className="gap-2">
      <Text accessibilityRole="header" className="text-sm font-semibold text-foreground">{title}</Text>
      {children}
    </View>
  )
}

function Muted({ text, testID }: { text: string; testID?: string }) {
  return <Text testID={testID} className="text-sm text-muted-foreground">{text}</Text>
}

function Card({ children, testID }: { children: ReactNode; testID?: string }) {
  return <View testID={testID} className="gap-1 rounded-lg border border-border p-3">{children}</View>
}

function ToolCard({ tool, open }: { tool: AppTool; open: () => void }) {
  return (
    <Card testID={`app-tool-${tool.name}`}>
      <View className="flex-row flex-wrap items-center gap-1.5">
        <Text selectable className="text-sm font-medium text-foreground">{tool.name}</Text>
        <StatusPill label={tool.read_only ? READ_ONLY : WRITES} tone={tool.read_only ? "ok" : "warn"} />
        {tool.destructive && <StatusPill label={DESTRUCTIVE} tone="error" />}
      </View>
      {tool.description !== "" && <Muted text={tool.description} />}
      <View className="mt-1 flex-row"><Button label={`Open ${tool.name}`} onPress={open} /></View>
    </Card>
  )
}

function Triggers({ name, triggers, setPaused }: { name: string; triggers: AppTrigger[]; setPaused: (paused: boolean, trigger?: string) => Promise<void> }) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  if (triggers.length === 0) return <Muted text={NO_TRIGGERS} />
  const running = triggers.some((trigger) => trigger.paused_at === null)

  async function change(paused: boolean, trigger?: string) {
    setBusy(true)
    setError(null)
    try {
      await setPaused(paused, trigger)
    } catch (failure) {
      setError(errorMessage(failure))
    } finally {
      setBusy(false)
    }
  }

  return (
    <>
      {error !== null && <Notice testID="app-triggers-error" tone="danger" text={error} />}
      {triggers.map((trigger) => {
        const when = triggerWhen(trigger)
        return (
          <Card key={trigger.name} testID={`app-trigger-${trigger.name}`}>
            <View className="flex-row items-center gap-2">
              <View className="min-w-0 flex-1 gap-0.5">
                <Text selectable className="text-sm font-medium text-foreground">{trigger.name}</Text>
                <Muted text={trigger.kind === "schedule" ? scheduleText(trigger.cron, trigger.timezone) : WEBHOOK} />
                {when !== null && <Text className="text-xs text-muted-foreground">{when}</Text>}
              </View>
              <Switch testID={`app-trigger-switch-${trigger.name}`} accessibilityLabel={`${name} ${trigger.name}`} value={trigger.paused_at === null} disabled={busy}
                onValueChange={(on) => void change(!on, trigger.name)} />
            </View>
            {trigger.last && <View className="flex-row flex-wrap items-center gap-1.5">
              <Text className="text-xs text-muted-foreground">{`Last fired ${relativeTime(trigger.last.scheduled_for)}`}</Text>
              <StatusPill label={OCCURRENCE_STATUS[trigger.last.status].label} tone={OCCURRENCE_STATUS[trigger.last.status].tone} />
            </View>}
          </Card>
        )
      })}
      <View className="flex-row">
        <Button testID="app-triggers-all" icon={running ? icons.stop : icons.refresh} label={running ? PAUSE_ALL : RESUME_ALL} busy={busy} onPress={() => void change(running)} />
      </View>
    </>
  )
}

function Connections({ bindings }: { bindings: AppBinding[] }) {
  if (bindings.length === 0) return <Muted text={NO_CONNECTIONS} />
  return bindings.map((binding) => {
    const { label, tone } = BINDING_STATUS[binding.status]
    return (
      <Card key={binding.role} testID={`app-binding-${binding.role}`}>
        <View className="flex-row flex-wrap items-center gap-1.5">
          <Text className="text-sm font-medium text-foreground">{binding.role}</Text>
          <StatusPill label={label} tone={tone} />
        </View>
        <Muted text={boundText(binding)} />
        {binding.service === MCP_SERVICE && <Text className="text-xs text-muted-foreground">{grantText(binding)}</Text>}
      </Card>
    )
  })
}

function Runs({ name }: { name: string }) {
  const runs = useAppRuns(name)
  return (
    <>
      {runs.error !== null && <Notice tone="danger" text={runs.error} />}
      {runs.items.length === 0 && (runs.busy ? <ActivityIndicator /> : <Muted testID="app-no-runs" text={NO_RUNS_YET} />)}
      {runs.items.map((run) => (
        <View key={run.run} testID={`app-run-${run.run}`} className="flex-row flex-wrap items-center gap-x-2 gap-y-1">
          <StatusPill label={RUN_STATUS[run.status].label} tone={RUN_STATUS[run.status].tone} />
          <Text className="text-sm text-foreground">{run.tool}</Text>
          <Text className="text-xs text-muted-foreground">{`${PRINCIPAL[run.principal]} · ${relativeTime(run.finished_at ?? run.started_at)}`}</Text>
        </View>
      ))}
      {runs.hasMore && <View className="flex-row"><Button testID="app-runs-more" label={OLDER_RUNS} busy={runs.busy} onPress={runs.more} /></View>}
    </>
  )
}

function Detail({ detail, setPaused, open }: { detail: AppDetail; setPaused: (paused: boolean, trigger?: string) => Promise<void>; open: (tool: AppTool) => void }) {
  const health = HEALTH[detail.health]
  return (
    <>
      <View className="gap-2">
        <View className="flex-row flex-wrap items-center gap-1.5">
          <StatusPill testID="app-detail-health" label={health.label} tone={health.tone} />
        </View>
        {detail.description !== "" && <Text selectable className="text-sm text-foreground">{detail.description}</Text>}
        {detail.ui && <Muted testID="app-ui-note" text={UI_ON_WEB} />}
      </View>
      <Section title={HEALTH_TITLE}>
        {detail.reasons.length === 0 ? <Muted text={NOTHING_NEEDS_ATTENTION} /> : detail.reasons.map((reason, index) => {
          const { title, advice } = reasonText(reason)
          return (
            <Card key={index} testID="app-reason">
              <Text className="text-sm font-medium text-foreground">{title}</Text>
              <Muted text={advice} />
            </Card>
          )
        })}
        {detail.running && <DetailRow label={RUNNING} value={`${detail.running.tool}, started ${relativeTime(detail.running.started_at)}`} />}
      </Section>
      <Section title={TOOLS}>
        {detail.tools.length === 0 ? <Muted text={NO_TOOLS} /> : detail.tools.map((tool) => <ToolCard key={tool.name} tool={tool} open={() => open(tool)} />)}
      </Section>
      <Section title={TRIGGERS}>
        <Triggers name={detail.name} triggers={detail.triggers} setPaused={setPaused} />
      </Section>
      <Section title={CONNECTIONS}>
        <Connections bindings={detail.bindings} />
      </Section>
      <Section title={RUNS}>
        <Runs name={detail.name} />
      </Section>
      <Section title={ABOUT}>
        <DetailRow label={REVISION} value={shortDigest(detail.revision)} />
        <DetailRow label={ACTIVE_SINCE} value={relativeTime(detail.activated_at)} />
        <DetailRow label={REVISIONS} value={String(detail.revisions.length)} />
        <DetailRow label={STATE} value={`${byteSize(detail.state.bytes)} of ${byteSize(detail.state.limit)}`} />
      </Section>
    </>
  )
}

/** App `name`'s health, tools, triggers, connections, recent runs and revision, read fresh as the app moves. */
export function AppSheet({ name, onClose }: { name: string; onClose: () => void }) {
  const { view, reload, setPaused } = useAppDetail(name)
  const api = useApp((state) => state.appsApi)
  const revision = useApp((state) => state.appChanges[name]?.revision)
  const [selection, select] = useState<ToolSelection | null>(null)
  const back = useCallback(() => select(null), [])
  const detail = view.state === "ready" && view.detail.name === name ? view.detail : null
  const current = selection && selection.api === api && selection.app === name && selection.revision === detail?.revision &&
    (revision === undefined || revision === selection.revision)
  return (
    <SheetFrame testID="app-sheet" visible onClose={() => { back(); onClose() }} header={<SheetTitle icon={APP_ICON}>{name}</SheetTitle>}>
      {current ? <ToolRunner selection={selection} back={back} reload={reload} /> : <SheetContent>
        {selection && <Notice tone="warning" text={APP_CHANGED} />}
        {view.state === "loading" && <ActivityIndicator testID="app-loading" accessibilityLabel={LOADING_APP} />}
        {view.state === "missing" && <Notice testID="app-missing" tone="warning" text={noApp(name)} />}
        {view.state === "failed" && <Notice testID="app-failed" tone="danger" text={view.message} action={<Button testID="app-retry" icon={icons.retry} label={RETRY} onPress={reload} />} />}
        {detail && <Detail detail={detail} setPaused={setPaused} open={(tool) => select({ api, app: name, revision: detail.revision, tool })} />}
      </SheetContent>}
    </SheetFrame>
  )
}
