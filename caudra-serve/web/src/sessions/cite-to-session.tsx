import { useCallback, useEffect, useRef, useState, type ReactNode } from "react"
import { SendIcon } from "lucide-react"

import { OfferButtons, SelectionOffer } from "#web/chat/cite"
import { citeInto, type CiteDestination } from "#web/chat/cite-source"
import type { Context } from "@/composer/draft"
import type { Source } from "@/sessions/source"
import { ADD_TO_SESSION, addToLabel, CHOOSE_SESSION, openSessionPicker, sendOrPick, sendOrPickFor } from "./send-to-session"
import { useSendTo, type SendToOptions } from "./use-send-to"

const NO_OPTIONS: SendToOptions = {}

function citing(context: Context) {
  return () => ({ context })
}

/** The offer over a selection `source` cites: Add to its session, and a chevron that picks another.
 * It ranks the sessions only while it shows. */
function SessionOffer({ source, options, context, done }: { source: Source; options: SendToOptions; context: Context; done: () => void }) {
  const sendTo = useSendTo(source, undefined, options)
  return (
    <OfferButtons
      label={addToLabel(sendTo.target)}
      icon={SendIcon}
      add={() => {
        done()
        sendOrPick(sendTo, citing(context))
        document.getSelection()?.removeAllRanges()
      }}
      more={{
        label: CHOOSE_SESSION,
        pick: () => {
          done()
          openSessionPicker(sendTo, citing(context))
        },
      }}
    />
  )
}

/** Sends what the sources inside the element `ref` holds cite, by the cite shortcut and the offer
 * over a selection, to the session `source` adds to, or to one picked from the offer's chevron.
 * `add` sends a context there too. `options` say how, as {@link useSendTo} takes them. */
export function useCiteToSession(source: Source, options: SendToOptions = NO_OPTIONS): { ref: (element: HTMLElement | null) => (() => void) | undefined; add: CiteDestination; offer: ReactNode } {
  const latest = useRef({ source, options })
  useEffect(() => {
    latest.current = { source, options }
  })
  const [add] = useState<CiteDestination>(() => (context: Context) => {
    sendOrPickFor(latest.current.source, citing(context), latest.current.options)
    document.getSelection()?.removeAllRanges()
    return true
  })
  const ref = useCallback((element: HTMLElement | null) => (element ? citeInto(element, add) : undefined), [add])
  const offer = <SelectionOffer accepts={(cited) => cited.destination === add} label={ADD_TO_SESSION}>{(context, done) => <SessionOffer source={source} options={options} context={context} done={done} />}</SelectionOffer>
  return { ref, add, offer }
}

/** {@link useCiteToSession} for the sources inside `children`, which it lays out as they are. */
export function CiteToSession({ source, children }: { source: Source; children: ReactNode }) {
  const { ref, offer } = useCiteToSession(source)
  return (
    <div ref={ref} className="contents">
      {children}
      {offer}
    </div>
  )
}
