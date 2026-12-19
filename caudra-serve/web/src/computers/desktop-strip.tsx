import { useState } from "react"
import { ChevronUpIcon, EyeIcon, HandIcon, KeyboardOffIcon, MessageSquareIcon, Undo2Icon, XIcon } from "lucide-react"

import type { ClientMessage } from "@/browser/schema"
import { stripText, type DesktopControl, type StripState } from "@/computers/desktop"
import { DESKTOP_CONTROL, DISMISS, HAND_BACK, HAND_BACK_MORE, KEEP_WATCHING, OWNER_CHIP, RELEASE_KEYBOARD, STEER_MORE, TAKE_OVER } from "@/computers/text"
import { Control } from "#web/browser/control"
import { HandBackForm, StopWaitingControl } from "#web/browser/hold"
import { ResumeControl, RunControls, SteerForm } from "#web/browser/run"
import { Popover, PopoverContent, PopoverTrigger } from "#web/components/ui/popover"
import { Sheet, SheetContent, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { STILL_MENU } from "./desktop-keys"

type Tone = "neutral" | "info" | "accent" | "warning" | "danger"

const TONES: Record<StripState["kind"], Tone> = {
  error: "danger",
  hold: "info",
  ignored: "accent",
  captured: "neutral",
  waiting: "warning",
  run: "neutral",
  agent: "neutral",
  user: "neutral",
  free: "neutral",
}

export type StripProps = {
  state: StripState
  control: DesktopControl | null
  send: (message: ClientMessage) => void
  unavailable: string | null
  takeOver: () => void
  keepWatching: () => void
  dismissError: () => void
  /** Lets the keyboard the desktop holds go. */
  release: () => void
}

/** The one line under the desktop's header that says who controls it and what goes on, with the next thing to do. Its
 * height never changes. */
export function ControlStrip(props: StripProps) {
  const { state } = props
  return (
    <div className="desktop-strip" data-testid="desktop-strip" data-state={state.kind} data-tone={TONES[state.kind]}>
      <StripStatus {...props} />
      <div className="desktop-strip-actions">
        <StripActions {...props} inline={false} />
      </div>
    </div>
  )
}

/** The strip on a narrow screen: its line, which opens a sheet with every control. */
export function CompactStrip(props: StripProps) {
  const [open, setOpen] = useState(false)
  const { state } = props
  return (
    <Sheet open={open} onOpenChange={setOpen}>
      <button
        className="desktop-strip desktop-strip-summary"
        data-testid="desktop-strip"
        data-state={state.kind}
        data-tone={TONES[state.kind]}
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => setOpen(true)}
      >
        <StripStatus {...props} />
        <ChevronUpIcon aria-hidden />
      </button>
      <SheetContent side="bottom" foldable={false} className={`desktop-sheet ${STILL_MENU}`}>
        <SheetHeader>
          <SheetTitle>{DESKTOP_CONTROL}</SheetTitle>
        </SheetHeader>
        <p className="desktop-sheet-text">{stripText(state)}</p>
        <div className="desktop-sheet-actions">
          <StripActions {...props} inline />
        </div>
      </SheetContent>
    </Sheet>
  )
}

function StripStatus({ state, control }: StripProps) {
  const text = stripText(state)
  const owner = control?.owner ?? "unclaimed"
  const alert = state.kind === "error"
  return (
    <p key={alert ? "alert" : "status"} className="desktop-strip-status" role={alert ? "alert" : "status"}>
      <span className="desktop-owner" data-testid="desktop-owner" data-owner={owner}>
        {OWNER_CHIP[owner]}
      </span>
      <span className="desktop-strip-text" title={text}>
        {text}
      </span>
    </p>
  )
}

/** Take over, as the strip's main action. */
function TakeOver({ takeOver, unavailable }: Pick<StripProps, "takeOver" | "unavailable">) {
  return (
    <Control className="browser-button desktop-primary" unavailable={unavailable} onClick={takeOver} data-testid="desktop-take-over">
      <HandIcon />
      <span>{TAKE_OVER}</span>
    </Control>
  )
}

function HandBack({ send, unavailable }: Pick<StripProps, "send" | "unavailable">) {
  return (
    <Control className="browser-button desktop-primary" unavailable={unavailable} onClick={() => send({ type: "handBack" })} data-testid="desktop-hand-back">
      <Undo2Icon />
      <span>{HAND_BACK}</span>
    </Control>
  )
}

/** The action the header keeps on a narrow screen, where the strip folds into a line: take over what the agent
 * controls, and hand back what the user does unless a session waits for it, whose note the sheet asks for. */
export function OwnershipAction(props: Pick<StripProps, "control" | "send" | "unavailable" | "takeOver">) {
  const { control } = props
  if (control?.owner === "agent") return <TakeOver {...props} />
  if (control?.owner === "user" && !control.hold) return <HandBack {...props} />
  return null
}

/** What the user can do in `state`: inline in a sheet, else with the forms in popovers. */
function StripActions({ state, send, unavailable, takeOver, keepWatching, dismissError, release, inline }: StripProps & { inline: boolean }) {
  const [steering, setSteering] = useState(false)
  switch (state.kind) {
    case "error":
      return (
        <button className="browser-button" aria-label={DISMISS} title={DISMISS} onClick={dismissError} data-testid="desktop-dismiss">
          <XIcon />
        </button>
      )
    case "hold":
      return (
        <>
          {inline ? (
            <HandBackForm key={state.hold.id} send={send} unavailable={unavailable} />
          ) : (
            <HandBackPopover key={state.hold.id} send={send} unavailable={unavailable} />
          )}
          <StopWaitingControl send={send} unavailable={unavailable} className="browser-button" />
        </>
      )
    case "ignored":
      return (
        <>
          <TakeOver takeOver={takeOver} unavailable={unavailable} />
          <button className="browser-button" aria-label={KEEP_WATCHING} title={KEEP_WATCHING} onClick={keepWatching} data-testid="desktop-keep-watching">
            <EyeIcon />
          </button>
        </>
      )
    case "captured":
      return (
        <>
          <button className="browser-button" onPointerDown={(event) => event.preventDefault()} onClick={release} data-testid="desktop-release">
            <KeyboardOffIcon />
            {RELEASE_KEYBOARD}
          </button>
          <HandBack send={send} unavailable={unavailable} />
        </>
      )
    case "waiting":
      return (
        <>
          <ResumeControl send={send} unavailable={unavailable} />
          <TakeOver takeOver={takeOver} unavailable={unavailable} />
        </>
      )
    case "run":
      return (
        <>
          <RunControls driving={state.driving} send={send} unavailable={unavailable} endable />
          {inline ? (
            <SteerForm send={send} unavailable={unavailable} />
          ) : (
            <Popover open={steering} onOpenChange={setSteering}>
              <PopoverTrigger className="browser-button" disabled={!!unavailable} title={unavailable ?? STEER_MORE} data-testid="desktop-steer">
                <MessageSquareIcon />
                <span className="browser-label">{STEER_MORE}</span>
              </PopoverTrigger>
              <PopoverContent align="end" className={`w-80 ${STILL_MENU}`}>
                <SteerForm send={send} unavailable={unavailable} sent={() => setSteering(false)} />
              </PopoverContent>
            </Popover>
          )}
          <TakeOver takeOver={takeOver} unavailable={unavailable} />
        </>
      )
    case "agent":
      return <TakeOver takeOver={takeOver} unavailable={unavailable} />
    case "user":
      return <HandBack send={send} unavailable={unavailable} />
    case "free":
      return null
  }
}

/** Hand back…, whose popover asks for the optional note. */
function HandBackPopover({ send, unavailable }: Pick<StripProps, "send" | "unavailable">) {
  const [open, setOpen] = useState(false)
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger className="browser-button desktop-primary" disabled={!!unavailable} title={unavailable ?? HAND_BACK_MORE} data-testid="desktop-hand-back">
        <Undo2Icon />
        {HAND_BACK_MORE}
      </PopoverTrigger>
      <PopoverContent align="end" className={`w-80 ${STILL_MENU}`}>
        <HandBackForm send={send} unavailable={unavailable} sent={() => setOpen(false)} autoFocus />
      </PopoverContent>
    </Popover>
  )
}
