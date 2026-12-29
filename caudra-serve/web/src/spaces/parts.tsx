import { useId, type ComponentProps, type KeyboardEvent, type ReactNode } from "react"
import { cn } from "cn"

import { Notice } from "#web/components/surfaces/notice"
import { StickyStack } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Switch } from "#web/components/ui/switch"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { Field } from "#web/env/env-sections"
import { useAutoFocus } from "#web/lib/soft-keyboard"
import type { SpaceId, SpaceItem, SpacesView, SpaceView } from "@/spaces/api"
import { itemKey, spaceOf, tickOf } from "@/spaces/model"
import { CHOOSE_SPACE, TRY_AGAIN } from "@/spaces/text"

/** A part of a page or a dialog, whose heading stays in sight while it scrolls. `box` ticks all of it. */
export function Group({ title, box, children, ...props }: { title: string; box?: ReactNode } & ComponentProps<"section">) {
  const id = useId()
  return (
    <section aria-labelledby={id} className="flex flex-col" {...props}>
      <StickyStack
        className={cn("-mx-4 px-4", !box && "-mt-1 -mb-1.25 py-1")}
        header={
          <h3 id={id} className="text-xs font-medium text-muted-foreground">
            {box ? <label className="flex cursor-pointer items-center gap-2 py-1 pointer-coarse:min-h-11 has-disabled:cursor-not-allowed">{box}{title}</label> : title}
          </h3>
        }
      >
        {children}
      </StickyStack>
    </section>
  )
}

/** Says what could not be loaded, and offers to try again. */
export function LoadFailed({ retry, children, ...props }: { retry: () => void; children: string } & ComponentProps<"div">) {
  return (
    <Notice tone="danger" role="alert" action={<Button type="button" size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={retry}>{TRY_AGAIN}</Button>} {...props}>
      {children}
    </Notice>
  )
}

/** Picks one of `spaces`, each named by where it is. A long path wraps, as its end says which space it is. */
export function SpaceSelect({ label, hideLabel, value, onChange, spaces, hint, problem, testId }: {
  label: string
  /** For a dialog whose title is the label already. */
  hideLabel?: boolean
  value: SpaceId | undefined
  onChange: (value: SpaceId) => void
  spaces: SpaceView[]
  hint?: string
  problem: string | null
  testId: string
}) {
  const id = useId()
  return (
    <Field id={id} label={label} hideLabel={hideLabel} hint={hint} problem={problem}>
      <Select value={value ?? ""} onValueChange={onChange}>
        <SelectTrigger id={id} aria-invalid={problem !== null} aria-describedby={problem ?? hint ? `${id}-hint` : undefined} className="min-h-8 w-full py-1 text-left whitespace-normal wrap-anywhere data-[size=default]:h-auto pointer-coarse:min-h-11 *:data-[slot=select-value]:line-clamp-none" data-testid={testId}>
          <SelectValue placeholder={CHOOSE_SPACE} />
        </SelectTrigger>
        <SelectContent className="max-w-120">
          {spaces.map((space) => <SelectItem key={space.id} value={space.id} className="wrap-anywhere pointer-coarse:min-h-11">{space.path}</SelectItem>)}
        </SelectContent>
      </Select>
    </Field>
  )
}

/** One of a few choices that stand side by side. */
export function Choice<T extends string>({ label, value, choices, off, onChange, testId }: {
  label: string
  value: T
  choices: Record<T, string>
  /** The choice that cannot be made now. */
  off?: T
  onChange: (value: T) => void
  testId: string
}) {
  return (
    <ToggleGroup type="single" role="radiogroup" aria-label={label} variant="outline" size="sm" spacing={0} value={value} onValueChange={(chosen) => { if (chosen) onChange(chosen as T) }} className="self-start" data-testid={testId}>
      {(Object.entries(choices) as [T, string][]).map(([choice, text]) => (
        <ToggleGroupItem key={choice} value={choice} disabled={choice === off} className="px-3 text-muted-foreground data-[state=on]:bg-primary data-[state=on]:text-primary-foreground pointer-coarse:min-h-11" data-testid={`${testId}-${choice}`}>
          {text}
        </ToggleGroupItem>
      ))}
    </ToggleGroup>
  )
}

/** One of a few choices below each other, each with what it means. The dialog around them opens on the chosen one. */
export function ChoiceCards<T extends string>({ label, value, choices, onChange, testId }: {
  label: string
  value: T
  choices: Record<T, { label: string; detail?: string }>
  onChange: (value: T) => void
  testId: string
}) {
  const id = useId()
  const focusChosen = useAutoFocus<HTMLInputElement>(undefined, true)
  /** An Enter that opened the dialog and is still held down would save it unseen. */
  const saveNothing = (event: KeyboardEvent) => { if (event.key === "Enter") event.preventDefault() }
  return (
    <div role="radiogroup" aria-label={label} onKeyDown={saveNothing} className="flex flex-col gap-1.5">
      {(Object.entries(choices) as [T, (typeof choices)[T]][]).map(([choice, { label, detail }]) => (
        <label key={choice} className="flex min-h-11 cursor-pointer items-start gap-2 rounded-lg border p-2.5 text-sm has-checked:border-primary has-checked:bg-primary/5 has-focus-visible:ring-2 has-focus-visible:ring-ring">
          <input
            ref={choice === value ? focusChosen : undefined}
            type="radio"
            name={id}
            checked={choice === value}
            onChange={() => onChange(choice)}
            aria-labelledby={`${id}-${choice}`}
            aria-describedby={detail && `${id}-${choice}-detail`}
            className="mt-0.5 size-4 shrink-0 accent-primary"
            data-testid={`${testId}-${choice}`}
          />
          <span className="flex min-w-0 flex-col gap-0.5">
            <span id={`${id}-${choice}`} className="font-medium">{label}</span>
            {detail && <span id={`${id}-${choice}-detail`} className="text-xs wrap-anywhere text-muted-foreground">{detail}</span>}
          </span>
        </label>
      ))}
    </div>
  )
}

/** Something to turn on or off, with what that does. */
export function Option({ label, detail, on, turn, testId }: { label: string; detail: string; on: boolean; turn: (on: boolean) => void; testId: string }) {
  const id = useId()
  return (
    <label className="flex min-h-11 cursor-pointer items-start gap-3">
      <Switch checked={on} onCheckedChange={turn} aria-labelledby={id} aria-describedby={`${id}-detail`} className="mt-0.5" data-testid={testId} />
      <span className="flex min-w-0 flex-col gap-0.5">
        <span id={id} className="font-medium">{label}</span>
        <span id={`${id}-detail`} className="text-xs text-muted-foreground">{detail}</span>
      </span>
    </label>
  )
}

/** Items to check, each beside the space it is in now. One whose name another of `among` has there also shows its detail,
 * such as the folder of a project. `checked` holds their ticks, which count for nothing while `disabled`. */
export function ItemChecks({ view, items, among = items, checked, disabled = false, onChange }: { view: SpacesView; items: SpaceItem[]; among?: SpaceItem[]; checked: string[]; disabled?: boolean; onChange: (checked: string[]) => void }) {
  const nameIn = ({ kind, name, home }: SpaceItem) => `${kind}/${home}/${name}`
  const twins = new Map<string, number>()
  for (const item of among) twins.set(nameIn(item), (twins.get(nameIn(item)) ?? 0) + 1)
  return (
    <ul className="flex flex-col">
      {items.map((item) => {
        const key = itemKey(item)
        const tick = tickOf(item)
        return (
          <li key={key}>
            <label className={cn("flex min-h-8 cursor-pointer items-center gap-2 py-1 pointer-coarse:min-h-11", disabled && "cursor-not-allowed opacity-60")}>
              <Checkbox checked={checked.includes(tick) && !disabled} disabled={disabled} onCheckedChange={(on) => onChange(on === true ? [...checked, tick] : checked.filter((known) => known !== tick))} data-testid="space-item-check" data-item={key} />
              <span className="min-w-0 flex-1 wrap-anywhere">
                {item.name}
                {twins.get(nameIn(item))! > 1 && <span className="block text-xs text-muted-foreground">{item.detail}</span>}
              </span>
              <span className="max-w-1/2 text-right text-xs wrap-anywhere text-muted-foreground">{spaceOf(view, item.home)?.path}</span>
            </label>
          </li>
        )
      })}
    </ul>
  )
}
