import { type ReactNode } from "react"
import { ChevronDownIcon, EllipsisVerticalIcon, LoaderCircleIcon, type LucideIcon } from "lucide-react"

import type { Computer } from "@/computers/api"
import { isSlow, type Health } from "@/computers/desktop"
import {
  CONNECTING,
  DISCONNECTED,
  framesText,
  IDENTITY,
  LIVE,
  MORE,
  pictureText,
  rateText,
  RECONNECTING,
  screenText,
  slowText,
  timingText,
} from "@/computers/text"
import type { NodeId } from "@/lib/node"
import type { ConnectionState } from "#web/browser/connection"
import { ActionItem, type MenuAction } from "#web/browser/menu"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "#web/components/ui/dropdown-menu"
import { Popover, PopoverContent, PopoverTrigger } from "#web/components/ui/popover"
import { MachineMark } from "#web/nodes/machine-mark"
import { STILL_MENU } from "./desktop-keys"
import { ComputerStatePill } from "./parts"
import type { ScreenSize } from "./use-desktop"

const CONNECTION_TEXT: Record<ConnectionState, string> = {
  connecting: CONNECTING,
  reconnecting: RECONNECTING,
  failed: DISCONNECTED,
  live: LIVE,
}

/** One of `options`, `[value, label]` pairs, of which `value` is chosen, or none when it names none. */
export type MenuChoice = { value: string; options: (readonly [string, string])[]; choose: (value: string) => void }

/** A group of menu entries under an optional heading, with a choice of one before its actions. */
export type MenuSection = { label?: string; choice?: MenuChoice; actions: MenuAction[] }

/** The state dot, the name whose popover tells the machine, image, state, screen, connection and how the frames keep
 * up, and the same in one muted line that truncates first. Without `name`, on a page titled with it, that line opens
 * the popover. */
export function Identity({
  node,
  name,
  computer,
  image,
  machine,
  connection,
  health,
  decodeMs,
  size,
}: {
  node: NodeId
  name: string | null
  computer: Computer | null
  image: string | null
  machine: string | null
  connection: ConnectionState | null
  health: Health
  /** How long a frame took to decode, on average over the last stats interval with frames. */
  decodeMs: number | null
  size: ScreenSize | null
}) {
  const screen = size && screenText(size.width, size.height)
  const meta = [machine, image, screen].filter(Boolean).join(" · ")
  const stats = health.stats
  return (
    <div className="desktop-identity">
      <span className="desktop-dot" data-state={connection ?? "off"} aria-hidden />
      <Popover>
        {name ? (
          <PopoverTrigger className="browser-button desktop-name" title={name} data-testid="desktop-name">
            <span className="truncate">{name}</span>
            <ChevronDownIcon aria-hidden />
          </PopoverTrigger>
        ) : (
          <PopoverTrigger className="browser-button desktop-summary" title={meta} data-testid="desktop-name">
            <MachineMark node={node} className="size-3" />
            <span className="truncate">{meta}</span>
            <ChevronDownIcon aria-hidden />
          </PopoverTrigger>
        )}
        <PopoverContent align="start" className={STILL_MENU}>
          <dl className="desktop-facts" data-testid="desktop-facts">
            {machine && <Fact name={IDENTITY.machine}>{machine}</Fact>}
            {image && <Fact name={IDENTITY.image}>{image}</Fact>}
            {computer && (
              <Fact name={IDENTITY.state}>
                <ComputerStatePill computer={computer} />
              </Fact>
            )}
            {screen && <Fact name={IDENTITY.screen}>{screen}</Fact>}
            {connection && <Fact name={IDENTITY.connection}>{CONNECTION_TEXT[connection]}</Fact>}
            {connection === "live" && stats && (
              <>
                <Fact name={IDENTITY.roundTrip}>{`${Math.round(stats.rttMs)} ms`}</Fact>
                <Fact name={IDENTITY.picture}>{pictureText(stats.quality, stats.scale, stats.codec === "png")}</Fact>
                <Fact name={IDENTITY.rate}>{rateText(stats.bytes)}</Fact>
                <Fact name={IDENTITY.frames}>{framesText(stats.produced, stats.sent, stats.acked, stats.refused)}</Fact>
                <Fact name={IDENTITY.timing}>{timingText(stats.sent ? stats.encodeMs / stats.sent : 0, decodeMs)}</Fact>
              </>
            )}
          </dl>
        </PopoverContent>
      </Popover>
      {name && meta && (
        <span className="desktop-meta" title={meta}>
          <MachineMark node={node} className="size-3" />
          <span className="truncate">{meta}</span>
        </span>
      )}
    </div>
  )
}

function Fact({ name, children }: { name: string; children: ReactNode }) {
  return (
    <div className="desktop-fact">
      <dt>{name}</dt>
      <dd>{children}</dd>
    </div>
  )
}

/** How the viewer's connection stands, shown only when it is not live and well. While it is not live the canvas says
 * so, with Retry once it is lost, so the badge keeps its text for screen readers and shows only the reconnecting
 * spinner. A live connection shows here only once several intervals in a row were slow. */
export function ConnectionBadge({ connection, health }: { connection: ConnectionState; health: Health }) {
  if (connection === "live") {
    if (!isSlow(health) || !health.stats) return null
    return (
      <span className="desktop-badge" data-tone="warning" data-testid="desktop-connection" data-state="slow">
        {slowText(health.stats.rttMs)}
      </span>
    )
  }
  return (
    <span className="desktop-badge" data-testid="desktop-connection" data-state={connection}>
      {connection === "reconnecting" && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
      <span className="sr-only">{CONNECTION_TEXT[connection]}</span>
    </span>
  )
}

/** A header menu of `sections`, whose trigger reads `label`, or which shows only `icon` in a narrow header. */
export function HeaderMenu({
  label,
  icon: Icon,
  sections,
  onOpenChange,
  testId,
  iconOnly = false,
  children,
}: {
  label: string
  icon: LucideIcon
  sections: MenuSection[]
  onOpenChange: (open: boolean) => void
  testId: string
  iconOnly?: boolean
  children?: ReactNode
}) {
  return (
    <DropdownMenu onOpenChange={onOpenChange}>
      <DropdownMenuTrigger className="browser-button" aria-label={label} title={label} data-testid={testId}>
        <Icon />
        {!iconOnly && <span className="browser-label">{label}</span>}
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className={`w-64 ${STILL_MENU}`}>
        {children}
        {sections.map((section, index) => (
          <MenuSectionItems key={section.label ?? index} section={section} separated={index > 0 || !!children} />
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

function MenuSectionItems({ section, separated }: { section: MenuSection; separated: boolean }) {
  return (
    <>
      {separated && <DropdownMenuSeparator />}
      {section.label && <DropdownMenuLabel>{section.label}</DropdownMenuLabel>}
      {section.choice && <ChoiceItems choice={section.choice} />}
      {section.actions.map((action) => (
        <ActionItem key={action.label} {...action} />
      ))}
    </>
  )
}

function ChoiceItems({ choice }: { choice: MenuChoice }) {
  return (
    <DropdownMenuRadioGroup value={choice.value} onValueChange={choice.choose}>
      {choice.options.map(([value, label]) => (
        <DropdownMenuRadioItem key={value} value={value}>
          {label}
        </DropdownMenuRadioItem>
      ))}
    </DropdownMenuRadioGroup>
  )
}

/** ⋯: the header's less used actions, and in a narrow header, the ones that folded into it. */
export function MoreMenu(props: { sections: MenuSection[]; onOpenChange: (open: boolean) => void; children?: ReactNode }) {
  return <HeaderMenu label={MORE} icon={EllipsisVerticalIcon} testId="desktop-more" iconOnly {...props} />
}

/** A header button that toggles, as `aria-pressed` says. */
export function Toggle({
  label,
  icon: Icon,
  pressed,
  toggle,
  testId,
}: {
  label: string
  icon: LucideIcon
  pressed: boolean
  toggle: () => void
  testId: string
}) {
  return (
    <button className="browser-button" aria-label={label} title={label} aria-pressed={pressed} onClick={toggle} data-testid={testId}>
      <Icon />
    </button>
  )
}
