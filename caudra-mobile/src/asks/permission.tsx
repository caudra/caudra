import { useMemo, useState } from "react"
import { Image, Text, View } from "react-native"

import type { PermissionOption } from "@agentclientprotocol/sdk"
import type { Clipped } from "@/chat/budget"
import { cutNote, FINAL_LINE_BREAK, linesNote, permissionReview, PREVIEW_MIME, WORKDIR, type Answer, type PermissionAction, type PermissionAsk } from "@/headless/asks"
import { SheetContent, Buttons, ErrorText, SheetButton } from "~/asks/controls"
import { icons } from "~/ui/icons"

const WHOLE_FILE = "Whole file"
const OTHER_INPUT = "Other input"
const SCOPES = "Scopes"
const THIS_CALL_ONLY = "This decision applies to this call only."
const AS_LONG_AS_NAMED = "An allow below lasts as long as it says."
const REVIEW_ON_COMPUTER = "Review on the computer to allow this call."
const SCROLL_TO_ALLOW = "Scroll to the end to allow"
const REMEMBER = "Remember a decision"
const KEYS = "Keys"
const PREVIEW_LABEL = "The screen around the target"
/** The shape of the screen the server crops around a single target. */
const PREVIEW_STYLE = { width: "100%", aspectRatio: 240 / 108 } as const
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

/** Every block wraps in the same evidence scroll. A grant waits until its end has been visible. */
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
type PermissionProps = { ask: PermissionAsk; answer: Answer; asker: string }

export function PermissionCard(props: PermissionProps) {
  const [review, setReview] = useState({ ask: props.ask, key: 0 })
  if (review.ask !== props.ask) setReview({ ask: props.ask, key: review.key + 1 })
  return <PermissionReview key={review.key} {...props} />
}

function PermissionReview({ ask, answer, asker }: PermissionProps) {
  const [seen, setSeen] = useState(false)
  const [confirm, setConfirm] = useState<PermissionOption | null>(null)
  const { faithful, title, place, targets, action, input, notes, scopes, preview } = useMemo(() => permissionReview(ask), [ask])
  const once = ask.options.find((option) => option.kind === "allow_once")
  const deny = ask.options.find((option) => option.kind === "reject_once")
  const select = (option: PermissionOption) => answer(ask.requestId, { outcome: { outcome: "selected", optionId: option.optionId } })
  const lasting = ask.options.filter((option) => option.kind === "allow_always" || option.kind === "reject_always")
  return (
    <SheetContent onEndReached={faithful && !seen ? () => setSeen(true) : undefined} footer={<>
      <Text testID="permission-lifetime" className="text-sm text-muted-foreground">{!faithful ? REVIEW_ON_COMPUTER : once ? THIS_CALL_ONLY : AS_LONG_AS_NAMED}</Text>
      <ErrorText text={ask.policyDenied} />
      {faithful && !seen && (once || lasting.some(option => option.kind === "allow_always")) && <Text className="text-sm text-muted-foreground">{SCROLL_TO_ALLOW}</Text>}
      <Buttons>
        {faithful && once && <SheetButton testID="permission-allow_once" tone="primary" icon={icons.approve} label="Allow once" disabled={!seen} onPress={() => select(once)} />}
        <SheetButton testID="permission-reject_once" icon={icons.deny} label="Deny" onPress={() => deny ? select(deny) : answer(ask.requestId, { outcome: { outcome: "cancelled" } })} />
      </Buttons>
    </>}>
      <Text className="text-sm text-muted-foreground">Requested by {asker}</Text>
      <Text className="text-base font-semibold text-foreground">{title}</Text>
      {place && <Text testID="permission-place" selectable className="text-sm text-muted-foreground">{place}</Text>}
      {preview?.image && <Image testID="permission-preview" accessibilityLabel={PREVIEW_LABEL} source={{ uri: `data:${PREVIEW_MIME};base64,${preview.image}` }} resizeMode="contain" style={PREVIEW_STYLE} className={BLOCK} />}
      {preview?.keys && <>
        <Text className="text-sm text-muted-foreground">{KEYS}</Text>
        <View className={`${BLOCK} p-2`}>
          <Text testID="permission-keys" selectable style={LEFT_TO_RIGHT} className="font-mono text-xs text-foreground">{preview.keys}</Text>
        </View>
      </>}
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
      {faithful && lasting.length > 0 && <>
        <Text className="text-sm text-muted-foreground">{REMEMBER}</Text>
        {lasting.map((option) => <SheetButton key={option.optionId} label={option.name} disabled={option.kind === "allow_always" && !seen} onPress={() => setConfirm(option)} />)}
        {confirm && <Buttons>
          <SheetButton label={`Confirm: ${confirm.name}`} disabled={confirm.kind === "allow_always" && !seen} onPress={() => select(confirm)} />
          <SheetButton label="Cancel" onPress={() => setConfirm(null)} />
        </Buttons>}
      </>}
    </SheetContent>
  )
}
