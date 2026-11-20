import { useMemo, useState } from "react"
import { Text, View } from "react-native"

import type { PermissionOption } from "@agentclientprotocol/sdk"
import type { Clipped } from "@/chat/budget"
import { cutNote, FINAL_LINE_BREAK, linesNote, permissionReview, WORKDIR, type Answer, type PermissionAction, type PermissionAsk } from "@/headless/asks"
import { Buttons, ErrorText, SheetButton } from "~/asks/controls"
import { icons } from "~/ui/icons"

const WHOLE_FILE = "Whole file"
const OTHER_INPUT = "Other input"
const SCOPES = "Scopes"
const THIS_CALL_ONLY = "This decision applies to this call only."
const REVIEW_ON_COMPUTER = "Review on the computer to allow this call."
const REMEMBER = "Remember a decision"
const BLOCK = "rounded-md bg-muted"
/** Commands and paths read left to right whatever script they hold, so no reordering hides an argument. */
const LEFT_TO_RIGHT = { writingDirection: "ltr", textAlign: "left" } as const
const DIFF_STYLES = {
  same: "text-muted-foreground",
  added: "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300",
  removed: "bg-red-500/10 text-red-700 dark:text-red-300",
} as const
const DIFF_MARKS = { same: " ", added: "+", removed: "-" } as const

function CutNote({ clipped }: { clipped: Clipped<unknown> }) {
  if (clipped.hidden === 0 && !clipped.uncounted) return null
  return <Text testID="permission-cut" className="text-xs text-muted-foreground">{cutNote(clipped.hidden, clipped.uncounted)}</Text>
}

function LinesNote({ lineCount }: { lineCount: number }) {
  const note = linesNote(lineCount)
  return note && <Text testID="permission-lines" className="text-xs text-muted-foreground">{note}</Text>
}

function Workdir({ workdir }: { workdir: string }) {
  return <Text selectable className="text-sm text-muted-foreground">{WORKDIR}: <Text style={LEFT_TO_RIGHT} className="font-mono text-foreground">{workdir}</Text></Text>
}

/** Text that wraps and keeps its line breaks, every line in the sheet's own scroll above its
 * buttons, so none can be allowed unseen. */
function Block({ clipped, testID, lineCount }: { clipped: Clipped<string>; testID: string; lineCount?: number }) {
  return (
    <>
      {lineCount !== undefined && <LinesNote lineCount={lineCount} />}
      <View className={`${BLOCK} p-2`}>
        <Text testID={testID} selectable style={LEFT_TO_RIGHT} className="font-mono text-xs text-foreground">{clipped.shown}</Text>
      </View>
      <CutNote clipped={clipped} />
    </>
  )
}

function DiffBlock({ action }: { action: Extract<PermissionAction, { kind: "diff" }> }) {
  const { lines, lineCount, finalLineBreak } = action
  return (
    <>
      <LinesNote lineCount={lineCount} />
      <View className={`${BLOCK} py-2`}>
        <Text testID="permission-diff" selectable style={LEFT_TO_RIGHT} className="font-mono text-xs">
          {lines.shown.map((line, index) => (
            <Text key={index} className={DIFF_STYLES[line.kind]}>
              {index > 0 ? "\n" : ""}
              {DIFF_MARKS[line.kind]} {line.text}
            </Text>
          ))}
        </Text>
        {finalLineBreak && <Text testID="permission-final-line-break" className={`font-mono text-xs ${DIFF_STYLES[finalLineBreak]}`}>{FINAL_LINE_BREAK[finalLineBreak]}</Text>}
      </View>
      <CutNote clipped={lines} />
    </>
  )
}

function Action({ action }: { action: PermissionAction }) {
  if (action.kind === "command") {
    return (
      <>
        <Block clipped={action.command} lineCount={action.lineCount} testID="permission-command" />
        {action.workdir !== null && <Workdir workdir={action.workdir} />}
      </>
    )
  }
  return (
    <View className="gap-1">
      <Text selectable className="font-mono text-sm text-foreground">
        <Text style={LEFT_TO_RIGHT}>{action.path}</Text>
        {action.wholeFile && <Text className="font-sans text-muted-foreground">{`  ${WHOLE_FILE}`}</Text>}
      </Text>
      <DiffBlock action={action} />
    </View>
  )
}

/** A permission ask as the sheet shows it: what the call runs or writes, the
 * rest of its input, its targets and the server's notes on its scopes. Only
 * a call shown whole may be allowed, and a lasting grant waits for a second press. */
export function PermissionCard({ ask, answer, asker }: { ask: PermissionAsk; answer: Answer; asker: string }) {
  const [confirm, setConfirm] = useState<{ ask: PermissionAsk; option: PermissionOption } | null>(null)
  const { faithful, title, targets, action, input, notes, scopes } = useMemo(() => permissionReview(ask), [ask])
  const once = ask.options.find((option) => option.kind === "allow_once")
  const deny = ask.options.find((option) => option.kind === "reject_once")
  const select = (option: PermissionOption) => answer(ask.requestId, { outcome: { outcome: "selected", optionId: option.optionId } })
  const lasting = ask.options.filter((option) => option.kind === "allow_always" || option.kind === "reject_always")
  return (
    <>
      <Text className="text-sm text-muted-foreground">Requested by {asker}</Text>
      <Text className="text-base font-semibold text-foreground">{title}</Text>
      {action && <Action action={action} />}
      {input && <>
        <Text className="text-sm text-muted-foreground">{OTHER_INPUT}</Text>
        <Block clipped={input} testID="permission-input" />
      </>}
      {notes && <Block clipped={notes} testID="permission-notes" />}
      {scopes.length > 0 && <Text className="text-sm text-muted-foreground">{SCOPES}</Text>}
      {scopes.map(({ scope, lineCount, workdir }, index) => (
        <View key={index} className="gap-1">
          <Block clipped={scope} lineCount={lineCount} testID="permission-scope" />
          {workdir !== null && <Workdir workdir={workdir} />}
        </View>
      ))}
      {targets.map(({ heading, target, lineCount, details }, index) => (
        <View key={index} className="gap-1">
          <Text className="text-sm text-muted-foreground">{heading}</Text>
          <Block clipped={target} lineCount={lineCount} testID="permission-target" />
          {details.map((detail) => <Text key={detail} selectable style={LEFT_TO_RIGHT} className="text-sm text-muted-foreground">{detail}</Text>)}
        </View>
      ))}
      <Text testID="permission-lifetime" className="text-sm text-muted-foreground">{faithful ? THIS_CALL_ONLY : REVIEW_ON_COMPUTER}</Text>
      <ErrorText text={ask.policyDenied} />
      <Buttons>
        {faithful && once && <SheetButton testID="permission-allow_once" tone="primary" icon={icons.approve} label="Allow once" onPress={() => select(once)} />}
        <SheetButton testID="permission-reject_once" icon={icons.deny} label="Deny" onPress={() => deny ? select(deny) : answer(ask.requestId, { outcome: { outcome: "cancelled" } })} />
      </Buttons>
      {faithful && lasting.length > 0 && <>
        <Text className="text-sm text-muted-foreground">{REMEMBER}</Text>
        {lasting.map((option) => <SheetButton key={option.optionId} label={option.name} onPress={() => setConfirm({ ask, option })} />)}
        {confirm?.ask === ask && <Buttons>
          <SheetButton label={`Confirm: ${confirm.option.name}`} onPress={() => select(confirm.option)} />
          <SheetButton label="Cancel" onPress={() => setConfirm(null)} />
        </Buttons>}
      </>}
    </>
  )
}
