import { useRouter } from "@tanstack/react-router"
import type { ComponentProps, ReactNode } from "react"

/** Where a link takes the workbench: a file, at a line, or a file's changes. */
export type Place = { file: string } | { diff: string }

export const OPEN_FULL = "Open full"

/** A link that opens `place` in the workbench beside the chat, or in a new tab when asked to. */
export function PlaceLink({ place, className, children, ...props }: { place: Place; className: string; children: ReactNode } & Omit<ComponentProps<"a">, "children">) {
  const router = useRouter({ warn: false })
  return (
    <a
      {...props}
      className={className}
      href={`?${new URLSearchParams(place)}`}
      onClick={(event) => {
        props.onClick?.(event)
        if (event.defaultPrevented) return
        if (router && !event.ctrlKey && !event.metaKey && !event.shiftKey && event.button === 0) {
          event.preventDefault()
          void router.navigate({ to: ".", search: (previous) => ({ ...previous, ...place }), replace: true })
        }
      }}
    >
      {children}
    </a>
  )
}

export function FileLink({ path, line, children }: { path: string; line?: number; children?: ReactNode }) {
  const file = line === undefined ? path : `${path}:${line}`
  return (
    <PlaceLink place={{ file }} className="break-all font-mono text-xs underline decoration-muted-foreground/50 underline-offset-4">
      {children ?? file}
    </PlaceLink>
  )
}

/** A line number that opens its file at that line, kept whole beside the text it numbers. */
export function LineLink({ path, line }: { path: string; line: number }) {
  return (
    <PlaceLink place={{ file: `${path}:${line}` }} className="shrink-0 font-mono text-xs tabular-nums underline decoration-muted-foreground/50 underline-offset-4">
      {line}
    </PlaceLink>
  )
}

/** Takes a call's file or change out of the chat into the workbench, which a row's line never does. */
export function OpenFull({ place }: { place: Place }) {
  return (
    <PlaceLink place={place} className="tool-open-full">
      {OPEN_FULL}
    </PlaceLink>
  )
}
