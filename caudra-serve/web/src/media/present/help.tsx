import { useState } from "react"
import { XIcon } from "lucide-react"

import { CLOSE, PRESENT_GESTURES, PRESENT_KEYS, PRESENT_KEYS_TITLE } from "../drawing-words"
import { useFocusInside } from "./focus"

/** Present's keys and gestures, which hold the focus while open. A click anywhere closes it. */
export function KeyHelp({ close }: { close: () => void }) {
  const [shown, setShown] = useState<HTMLElement | null>(null)
  useFocusInside(shown)
  return (
    <div className="absolute inset-0 z-20 flex items-center justify-center bg-black/60 p-4" onClick={close}>
      <section ref={setShown} tabIndex={-1} role="dialog" aria-label={PRESENT_KEYS_TITLE} className="flex outline-none max-h-full w-full max-w-md flex-col gap-3 overflow-y-auto rounded-lg border bg-popover p-4 text-sm text-popover-foreground shadow-lg" data-testid="present-keys">
        <header className="flex items-center justify-between">
          <h2 className="font-medium">{PRESENT_KEYS_TITLE}</h2>
          <button type="button" className="media-action" onClick={close} aria-label={CLOSE} title={CLOSE}>
            <XIcon className="size-4" />
          </button>
        </header>
        <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1.5">
          {PRESENT_KEYS.map(([keys, action]) => (
            <div key={action} className="contents">
              <dt className="flex flex-wrap gap-1">
                {keys.map((key) => (
                  <kbd key={key} className="rounded border bg-muted px-1.5 font-mono text-xs">
                    {key}
                  </kbd>
                ))}
              </dt>
              <dd>{action}</dd>
            </div>
          ))}
        </dl>
        <p className="text-muted-foreground">{PRESENT_GESTURES}</p>
      </section>
    </div>
  )
}
