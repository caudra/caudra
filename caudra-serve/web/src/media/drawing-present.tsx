import { useEffect, useEffectEvent, useMemo, useRef, useState } from "react"
import { createPortal } from "react-dom"
import { AtSignIcon, ChevronLeftIcon, ChevronRightIcon, GalleryHorizontalIcon, KeyboardIcon, LayoutGridIcon, MaximizeIcon, MinimizeIcon, MonitorUpIcon, PencilLineIcon, XIcon } from "lucide-react"
import { toast } from "sonner"

import { NearRoot } from "#web/chat/near"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { useResolvedTheme } from "#web/components/theme"
import { toggleFullscreen, useFullscreen } from "#web/hooks/use-fullscreen"
import { turns } from "#web/lib/turns"
import { isFields, type Fields } from "@/drawing/restore"
import { MAX_SLIDE_NUMBER } from "@/drawing/slide-limits"
import { shownOnSlide, slidesOf, stepsOf, visibleSlides, type Slide } from "@/drawing/slides"
import { randomId } from "@/lib/random-id"
import { downloadBlob, mediaError } from "./client"
import { DrawingExportMenu, slidePngName, type DeckExport, type Exports } from "./drawing-export-menu"
import { slidePicture, slidePictureKey, usePicture, VIEW_PIXELS, type PictureOptions } from "./drawing-render"
import {
  ADD_SLIDE,
  AUDIENCE_BLOCKED,
  AUDIENCE_PLACED,
  BUSY,
  DRAW,
  FULL_SCREEN,
  INK_NOT_KEPT,
  LEAVE_FULL_SCREEN,
  LEAVE_PRESENTING,
  LEAVE_UNSAVED_NOTES,
  NEXT,
  OPEN_AUDIENCE,
  OVERVIEW,
  PRESENT_KEYS_TITLE,
  PRESENTER,
  PRESENTING,
  PREVIOUS,
  RIVAL_PRESENTER,
  slidePosition,
  SLIDES,
  slideTitle,
  stepPosition,
  TALK_ENDED,
  typedSlide,
  UNSAVED_NOTES_DETAIL,
} from "./drawing-words"
import { openAudience, type AudienceOpened, type AudienceWindow } from "./present/audience"
import type { DeckChange } from "./present/change"
import { useFocusInside } from "./present/focus"
import { GoTo } from "./present/goto"
import { KeyHelp } from "./present/help"
import { fileWithInk } from "./present/ink"
import { InkLayer } from "./present/ink-layer"
import { InkBar, useInk } from "./present/ink-tools"
import { activatesControl, commandOf, isDigit, overviewMove, releaseClicked, typedNumber, typesText, type Command } from "./present/keys"
import { LaserDot } from "./present/laser"
import type { PresentRole } from "./present/link"
import { FIRST, jumpTo, locate, nextStep, pictureStep, placed, previousStep, slideAway, type Place, type Position } from "./present/navigation"
import { fileWithNotes } from "./present/notes"
import { Overview, overviewColumns } from "./present/overview"
import { NearSlide, SlideImage } from "./present/picture"
import { Presenter } from "./present/presenter"
import { useNoteDrafts } from "./present/slide-notes"
import { Stage } from "./present/stage"
import { audienceSync, channelName, FORWARDED, presenterSync, type Blank, type LiveInk, type PageInk, type PresentState, type SlidePoint } from "./present/sync"
import { STOPPED, type TimerState } from "./present/timer"
import { motionMs, motionOf, reducedMotion, type Motion } from "./present/transition"
import { useWakeLock } from "./present/wake-lock"

/** How long the slide's name stays before it fades. */
const CAPTION_MS = 2_000
/** A strip picture's pixels. */
const STRIP_PIXELS = 40_000
/** An overview picture's pixels. */
const OVERVIEW_PIXELS = 120_000
/** How long Present stays on a slide before the address and the page's memory follow it, so a
 * run of key presses writes once. */
export const PLACE_WRITE_MS = 250
/** The most digits a typed slide number holds. */
const MAX_TYPED = String(MAX_SLIDE_NUMBER).length
/** An open menu, whose keys move between its items rather than between slides. */
const MENU = '[role="menu"]'
const MODIFIER_KEYS: ReadonlySet<string> = new Set(["Shift", "Control", "Alt", "Meta", "AltGraph", "CapsLock"])
const LAYER = "absolute inset-0 flex items-center justify-center"
const AT_START: Place = { ...FIRST, id: null }
/** The key of the slide's picture while moves do not animate, so it shows the picture it left until
 * the one it reached is drawn. */
const SHOWN_LAYER = "shown"

type Layer = "overview" | "go-to"
/** The picture a move leaves, shown under the one it reaches while `motion` runs. */
interface Leaving {
  slide: Slide
  step: number | undefined
  motion: Motion
  key: number
}

/** What lets Present run a talk across windows: the window it is, none for Present alone, the talk
 * its address names, how it becomes the presenter's window of a talk, the address of the audience's
 * window of a talk at a place, and the deck the windows share. */
export interface Talk {
  role: PresentRole | null
  id: string | null
  become: (role: PresentRole, talk: string) => void
  audienceHref: (place: Place, talk: string) => string | null
  deck: string
}

/** The frames of the drawing file `text` as the slides Present shows, hidden ones left out, or
 * none when it does not parse. */
export function deckOf(text: string): { file: Fields; slides: Slide[] } | null {
  try {
    const file: unknown = JSON.parse(text)
    if (!isFields(file) || !Array.isArray(file.elements)) return null
    return { file, slides: visibleSlides(slidesOf(file.elements.filter(isFields))) }
  } catch {
    return null
  }
}

function samePosition(one: Position, other: Position): boolean {
  return one.slide === other.slide && one.step === other.step
}

/** The pixels a slide's picture holds to fill the screen at its device pixels, at most `VIEW_PIXELS`. */
function screenPixels(): number {
  const pixels = Math.round(screen.width * screen.height * devicePixelRatio ** 2)
  return pixels > 0 ? Math.min(VIEW_PIXELS, pixels) : VIEW_PIXELS
}

/** Shows `deck`, a drawing file, a slide at a time over the whole page,
 * from `start`, and to each other place `addressed` names, as going back and forward through the
 * page's history does, and to the place `addressed` names whenever `historyEntry`, the page's place
 * in its history, changes, even when that is where Present was before its last move.
 * Keys, swipes and taps move by a step or a slide, a held pointer draws a fading laser trail that
 * only the screen shows, and `addSlide`, when given, adds the slide shown to a session. It holds the
 * focus while open, so no control under it takes a key, and gives it back once it closes.
 * The overview, a box to find a slide, a blank screen, and the key help open over the slide.
 * A changed `deck` keeps the slide shown by its frame. `moved` hears where Present settles, and
 * `close` where it was left. The Export menu downloads the slide shown as a PNG, and with
 * `exportDeck` the whole deck too, one export at a time with the drawing's other menus through
 * `exports`.
 *
 * Draw, or D, turns on ink mode, in which a drag draws over the slide, and a stylus draws without
 * it. The ink stays with its slide while Present runs, and Keep on slide puts it into the
 * drawing through `changeDeck`, which also saves the notes the presenter's view edits; without it
 * neither changes the file.
 *
 * With `talk`, Presenter, or P, turns the page into the presenter's view and opens a window for the
 * audience, which follows the presenter's slide, step, blank screen, laser, and ink over a
 * `BroadcastChannel`, and passes the keys that move the talk back to the presenter. */
export function DrawingPresent({
  deck,
  start,
  addressed,
  historyEntry,
  close,
  moved,
  addSlide,
  exports,
  exportDeck,
  talk,
  changeDeck,
}: {
  deck: { file: Fields; slides: Slide[] }
  start?: Place | null
  addressed?: Place | null
  historyEntry?: number
  close: (place: Place) => void
  moved?: (place: Place) => void
  addSlide?: (slide: Slide, title: string, ids: string[]) => void
  exports: Exports
  exportDeck?: (kind: DeckExport) => Promise<unknown>
  talk?: Talk
  changeDeck?: (change: DeckChange) => Promise<void>
}) {
  const { file, slides } = deck
  const theme = useResolvedTheme()
  const fullscreen = useFullscreen()
  const [place, setPlace] = useState(start ?? AT_START)
  const [motion, setMotion] = useState<Motion>("none")
  const [leaving, setLeaving] = useState<Leaving | null>(null)
  const [captioned, setCaptioned] = useState(true)
  const [strip, setStrip] = useState(false)
  const [stripView, setStripView] = useState<HTMLElement | null>(null)
  const [stripTurns] = useState(() => turns(slides.length, BUSY))
  const [pixels] = useState(screenPixels)
  const [layer, setLayer] = useState<Layer | null>(null)
  const [selected, setSelected] = useState(0)
  const [blank, setBlank] = useState<Blank | null>(null)
  const [help, setHelp] = useState(false)
  const [typed, setTyped] = useState("")
  const [timer, setTimer] = useState<TimerState>(STOPPED)
  const [cursor, setCursor] = useState<SlidePoint | null>(null)
  const [audience, setAudience] = useState<AudienceOpened | null>(null)
  const [presenterId] = useState(randomId)
  const [ownTalk] = useState(randomId)
  const [rival, setRival] = useState(false)
  const [ended, setEnded] = useState(false)
  const [heardInk, setHeardInk] = useState<PageInk | null>(null)
  const [heardLive, setHeardLive] = useState<LiveInk | null>(null)
  const [keeping, setKeeping] = useState(false)
  const [keptInk, setKeptInk] = useState<{ file: Fields; frame: string; ids: ReadonlySet<string> } | null>(null)
  const [dialog, setDialog] = useState<HTMLElement | null>(null)
  const grid = useRef<HTMLElement | null>(null)
  const moves = useRef(0)
  const toPresenter = useRef<((command: Command) => void) | null>(null)
  const publish = useRef<ReturnType<typeof presenterSync> | null>(null)
  const audienceWindow = useRef<AudienceWindow | null>(null)
  const role = talk?.role ?? null
  const talkId = talk?.id ?? ownTalk
  useWakeLock()
  useFocusInside(dialog)

  const elements = useMemo(() => (Array.isArray(file.elements) ? file.elements.filter(isFields) : []), [file])
  const stepsAt = useMemo(() => {
    const known = new Map<string, number>()
    return (index: number) => {
      const slide = slides[index]
      if (!slide) return 0
      const steps = known.get(slide.id) ?? stepsOf(elements, slide)
      known.set(slide.id, steps)
      return steps
    }
  }, [elements, slides])
  const count = slides.length
  const at = locate(slides, place, stepsAt)
  const steps = stepsAt(at.slide)
  const slide = slides[at.slide]!
  const title = slideTitle(slide.name, at.slide)
  const atEnd = at.slide === count - 1 && at.step === steps
  const options: PictureOptions = { theme, pixels }
  const shownOptions = { ...options, step: pictureStep(at, stepsAt) }
  const ink = useInk(slide.id, at.step, (stroke) => publish.current?.publishLive({ slide: slide.id, stroke }))
  const aspect = slide.box.width / slide.box.height
  const upcoming = [...(at.step < steps ? [{ slide: at.slide, step: at.step + 1 }] : []), ...(at.slide < count - 1 ? [{ slide: at.slide + 1, step: 0 }] : [])]

  const keptPicture = usePicture(keptInk !== null && keptInk.file !== file ? slidePictureKey(file, slide, shownOptions) : null)
  useEffect(() => {
    if (keptInk === null || keptPicture === undefined) return
    ink.forget(keptInk.frame, keptInk.ids)
    setKeptInk(null)
    setKeeping(false)
  }, [keptInk, keptPicture])

  const go = (to: Position) => {
    if (to.slide === at.slide && to.step === at.step) return
    const next = motionOf(at, to, (index) => slides[index]?.transition ?? null, reducedMotion())
    setMotion(next)
    setLeaving(next === "none" ? null : { slide, step: pictureStep(at, stepsAt), motion: next, key: ++moves.current })
    setPlace(placed(slides, to))
  }
  const stepBy = (by: number) => go(by > 0 ? nextStep(at, count, stepsAt) : previousStep(at, stepsAt))
  const saveNotes = changeDeck && ((frame: string, notes: string, base: string) => changeDeck((text) => fileWithNotes(text, frame, notes, base)))
  const drafts = useNoteDrafts(saveNotes)
  const [confirmLeave, setConfirmLeave] = useState(false)
  const leaveNow = () => {
    publish.current?.end(true)
    close(placed(slides, at))
  }
  /** Leaves Present, once the presenter confirms it when edited notes are not saved. */
  const leave = () => (drafts.unsaved ? setConfirmLeave(true) : leaveNow())
  const openSlide = (index: number) => {
    setLayer(null)
    go(jumpTo(index, count))
  }
  /** Turns the page into the presenter's view and opens the audience's window at the slide shown, or
   * brings it forward while it is open. */
  const openPresenter = () => {
    if (!talk) return
    if (role !== "presenter") talk.become("presenter", talkId)
    const open = audienceWindow.current
    if (open && !open.closed) return open.focus()
    const href = talk.audienceHref(placed(slides, at), talkId)
    if (href === null) return
    const { shown, placed: moved } = openAudience(href, window)
    audienceWindow.current = shown
    setAudience(shown ? "opened" : "blocked")
    void moved.then((done) => done && setAudience("placed"))
  }

  const shownState = { slide: { id: slide.id, index: at.slide }, step: at.step, blank, timer, cursor }
  const published = useEffectEvent(() => publish.current?.publish(shownState))
  const publishedInk = useEffectEvent(() => publish.current?.publishInk({ slide: slide.id, strokes: ink.shown }))
  const forwarded = useEffectEvent((command: Command) => {
    if (blank === null) runCommand(command)
    else setBlank(command !== blank && (command === "black" || command === "white") ? command : null)
  })
  const follow = useEffectEvent((state: PresentState) => {
    setEnded(false)
    setBlank(state.blank)
    setCursor(state.cursor)
    go(locate(slides, { id: state.slide.id, slide: state.slide.index, step: state.step }, stepsAt))
  })
  /** Shows the audience that the talk ended, or closes its window when the presenter left the talk and
   * the presenter's page opened the window. */
  const talkEnded = useEffectEvent((left: boolean) => {
    setEnded(true)
    setHeardInk(null)
    setHeardLive(null)
    if (left && window.opener) window.close()
  })
  useEffect(() => {
    if (talk === undefined || role === null) return
    const port = new BroadcastChannel(channelName(talk.deck, talkId))
    if (role === "presenter") {
      const sync = presenterSync(port, presenterId, forwarded, setRival)
      const gone = () => sync.end(false)
      publish.current = sync
      published()
      publishedInk()
      window.addEventListener("pagehide", gone)
      return () => {
        window.removeEventListener("pagehide", gone)
        publish.current = null
        gone()
        sync.close()
        port.close()
      }
    }
    const sync = audienceSync(port, follow, { ink: setHeardInk, live: setHeardLive, end: talkEnded })
    toPresenter.current = sync.command
    return () => {
      toPresenter.current = null
      sync.close()
      port.close()
    }
  }, [talk?.deck, role, talkId])
  useEffect(() => published(), [slide.id, at.slide, at.step, blank, timer, cursor])
  useEffect(() => publishedInk(), [slide.id, ink.shown])

  useEffect(() => {
    setCaptioned(true)
    const timer = setTimeout(() => setCaptioned(false), CAPTION_MS)
    return () => clearTimeout(timer)
  }, [at.slide])
  useEffect(() => {
    if (leaving === null) return
    const timer = setTimeout(() => setLeaving(null), motionMs(leaving.motion))
    return () => clearTimeout(timer)
  }, [leaving])
  /** The place the address holds as far as Present knows: the one it opened at or last moved to,
   * or the one Present last told `moved`. */
  const told = useRef<Position | null>(addressed ?? null)
  const settle = useEffectEvent(() => {
    const place = placed(slides, at)
    if (told.current !== null && samePosition(told.current, place)) return
    told.current = place
    moved?.(place)
  })
  const settling = useRef<ReturnType<typeof setTimeout>>(undefined)
  /** Takes the place the history entry the page went back or forward to names, dropping a move not
   * yet told, which would otherwise land in that entry. */
  const enterEntry = useEffectEvent(() => {
    clearTimeout(settling.current)
    told.current = addressed ?? null
    if (addressed) go(locate(slides, addressed, stepsAt))
  })
  const entered = useRef(historyEntry)
  useEffect(() => {
    if (entered.current === historyEntry) return
    entered.current = historyEntry
    enterEntry()
  }, [historyEntry])
  const followAddress = useEffectEvent((place: Place) => {
    if (told.current !== null && samePosition(told.current, place)) return
    told.current = place
    go(locate(slides, place, stepsAt))
  })
  useEffect(() => {
    if (addressed) followAddress(addressed)
  }, [addressed?.slide, addressed?.step])
  useEffect(() => {
    settling.current = setTimeout(settle, PLACE_WRITE_MS)
    return () => clearTimeout(settling.current)
  }, [slide.id, at.slide, at.step])
  useEffect(
    () => () => {
      if (document.fullscreenElement) void document.exitFullscreen().catch(() => {})
    },
    []
  )

  const toggleScreen = () => {
    if (document.fullscreenEnabled) toggleFullscreen()
  }

  /** Runs `command` while no layer covers the slide, and answers whether it took the key. */
  const runCommand = (command: Command): boolean => {
    const pending = typed
    if (!isDigit(command) && command !== "backspace") setTyped("")
    switch (command) {
      case "next-step":
        stepBy(1)
        break
      case "previous-step":
        stepBy(-1)
        break
      case "next-slide":
        go(slideAway(at, 1, count))
        break
      case "previous-slide":
        go(slideAway(at, -1, count))
        break
      case "first":
        go(FIRST)
        break
      case "last":
        go(jumpTo(count - 1, count))
        break
      case "enter":
        if (pending === "") return false
        go(jumpTo(Number(pending) - 1, count))
        break
      case "backspace":
        if (pending === "") return false
        setTyped(pending.slice(0, -1))
        break
      case "escape":
        if (ink.pen.active) ink.stop()
        else if (pending === "") leave()
        break
      case "fullscreen":
        toggleScreen()
        break
      case "overview":
        setSelected(at.slide)
        setLayer("overview")
        break
      case "go-to":
        setLayer("go-to")
        break
      case "black":
      case "white":
        setBlank(command)
        break
      case "help":
        setHelp(true)
        break
      case "presenter":
        if (!talk) return false
        openPresenter()
        break
      case "draw":
        ink.toggle()
        break
      case "eraser":
        ink.toggleEraser()
        break
      case "undo":
        ink.undo()
        break
      case "redo":
        ink.redo()
        break
      case "clear-ink":
        ink.clear()
        break
      default:
        setTyped(typedNumber(pending, command, MAX_TYPED))
    }
    return true
  }

  /** Runs the command `command` gives the overview, and answers whether it took the key. */
  const overviewCommand = (command: Command): boolean => {
    if (command === "escape" || command === "overview") setLayer(null)
    else if (command === "enter") openSlide(selected)
    else if (command === "help") setHelp(true)
    else {
      const to = overviewMove(selected, command, overviewColumns(grid.current), count)
      if (to === null) return false
      setSelected(to)
    }
    return true
  }

  const onKey = useEffectEvent((event: KeyboardEvent) => {
    const target = event.target instanceof Element ? event.target : null
    if (event.isComposing || confirmLeave || target?.closest(MENU)) return
    const consume = () => {
      event.preventDefault()
      event.stopPropagation()
    }
    const typing = typesText(target, event.key)
    if (role === "audience") {
      const pressed = commandOf(event)
      if (pressed === "fullscreen") toggleScreen()
      else if (pressed === "escape") {
        if (document.fullscreenElement) void document.exitFullscreen().catch(() => {})
      } else if (pressed !== null && FORWARDED.has(pressed)) toPresenter.current?.(pressed)
      else return
      return consume()
    }
    if (blank !== null && !(role === "presenter" && typing)) {
      if (MODIFIER_KEYS.has(event.key)) return
      setBlank(null)
      return consume()
    }
    if (layer === "go-to") {
      if (event.key !== "Escape") return
      setLayer(null)
      return consume()
    }
    if (typing || activatesControl(target, event.key)) return
    const pressed = commandOf(event, ink.pen.active)
    if (pressed === null) return
    if (help) {
      if (pressed === "escape" || pressed === "help") setHelp(false)
      return consume()
    }
    if (layer === "overview" ? overviewCommand(pressed) : runCommand(pressed)) consume()
  })
  useEffect(() => {
    window.addEventListener("keydown", onKey, true)
    return () => window.removeEventListener("keydown", onKey, true)
  }, [])

  const audienceView = role === "audience"
  const forward = (command: Command) => toPresenter.current?.(command)
  /** Puts the ink over the slide shown into the drawing, each stroke from the step it was drawn at,
   * and drops it from the ink layer once the picture of the changed drawing shows. */
  const keepInk =
    changeDeck &&
    (() => {
      const strokes = ink.page.strokes
      const kept = { file, frame: slide.id, ids: new Set(strokes.map(({ id }) => id)) }
      setKeeping(true)
      changeDeck((text) => fileWithInk(text, kept.frame, strokes, ink.stepOf)).then(
        () => setKeptInk(kept),
        (error: unknown) => {
          toast.error(INK_NOT_KEPT, { description: mediaError(error) })
          setKeeping(false)
        }
      )
    })
  /** Downloads the slide as shown, at its step, named as an export of the deck's steps names it. */
  const savePng = () => slidePicture(file, slide, { ...shownOptions, pixels: VIEW_PIXELS }).then((png) => downloadBlob(png, slidePngName(at.slide + 1, title, steps > 0 ? at.step : null)))
  const heard = heardInk?.slide === slide.id ? heardInk.strokes : []
  const heardStroke = heardLive?.slide === slide.id ? heardLive.stroke : null
  const fullscreenButton = fullscreen !== null && (
    <button type="button" className="media-action text-white" aria-pressed={fullscreen} onClick={toggleFullscreen} aria-label={fullscreen ? LEAVE_FULL_SCREEN : FULL_SCREEN} title={fullscreen ? LEAVE_FULL_SCREEN : FULL_SCREEN}>
      {fullscreen ? <MinimizeIcon className="size-4" /> : <MaximizeIcon className="size-4" />}
    </button>
  )
  const inkLayer = audienceView ? <InkLayer strokes={heard} live={heardStroke} aspect={aspect} theme={theme} /> : <InkLayer strokes={ink.shown} aspect={aspect} theme={theme} pen={ink.pen} />
  return createPortal(
    <div ref={setDialog} tabIndex={-1} role="dialog" aria-modal="true" aria-label={PRESENTING} className="fixed inset-0 z-50 flex flex-col bg-black text-white outline-none select-none" data-testid="drawing-present" data-role={role ?? undefined} onClick={(event) => releaseClicked(event.target, event.detail)}>
      {audienceView ? (
        <>
          <span className="sr-only" data-testid="slide-caption">
            {slidePosition(at.slide, count)} {title}
          </span>
          {fullscreen === false && <div className="absolute top-0 right-0 z-40 p-1 opacity-0 transition-opacity focus-within:opacity-100 hover:opacity-100">{fullscreenButton}</div>}
        </>
      ) : (
        <div className="flex shrink-0 items-center gap-1 p-1">
          <button type="button" className="media-action text-white" onClick={leave} aria-label={LEAVE_PRESENTING} title={LEAVE_PRESENTING}>
            <XIcon className="size-4" />
          </button>
          <span className="min-w-0 flex-1 truncate px-1 text-sm" data-testid="slide-caption">
            <span className="opacity-70">{slidePosition(at.slide, count)}</span>{" "}
            <span className={`transition-opacity duration-500 ${captioned || typed !== "" ? "opacity-100" : "opacity-0"}`}>{typed === "" ? title : typedSlide(typed)}</span>
          </span>
          {rival && (
            <span className="shrink-0 px-1 text-xs text-amber-300" role="status" data-testid="rival-presenter">
              {RIVAL_PRESENTER}
            </span>
          )}
          {audience === "placed" || audience === "blocked" ? (
            <span className="shrink-0 px-1 text-xs" role="status" data-testid="audience-status">
              {audience === "placed" ? AUDIENCE_PLACED : AUDIENCE_BLOCKED}
            </span>
          ) : null}
          {steps > 0 && role !== "presenter" && (
            <span className="shrink-0 px-1 text-xs opacity-70" data-testid="slide-step">
              {stepPosition(at.step, steps)}
            </span>
          )}
          {talk && (
            <button type="button" className="media-action text-white" onClick={openPresenter}>
              <MonitorUpIcon className="size-4" />
              {role === "presenter" ? OPEN_AUDIENCE : PRESENTER}
            </button>
          )}
          <button type="button" className="media-action text-white" aria-pressed={strip} onClick={() => setStrip(!strip)}>
            <GalleryHorizontalIcon className="size-4" />
            {SLIDES}
          </button>
          <button type="button" className="media-action text-white" aria-pressed={layer === "overview"} onClick={() => (layer === "overview" ? setLayer(null) : runCommand("overview"))} aria-label={OVERVIEW} title={OVERVIEW}>
            <LayoutGridIcon className="size-4" />
          </button>
          <button type="button" className="media-action text-white" aria-pressed={ink.pen.active} onClick={ink.toggle}>
            <PencilLineIcon className="size-4" />
            {DRAW}
          </button>
          {addSlide && (
            <button type="button" className="media-action text-white" onClick={() => addSlide(slide, title, shownOnSlide(elements, slide).flatMap(({ id }) => (typeof id === "string" ? [id] : [])))}>
              <AtSignIcon className="size-4" />
              {ADD_SLIDE}
            </button>
          )}
          <DrawingExportMenu className="media-action text-white" exports={exports} exportDeck={exportDeck} slidePng={savePng} />
          {fullscreenButton}
          <button type="button" className="media-action text-white" aria-pressed={help} onClick={() => setHelp(!help)} aria-label={PRESENT_KEYS_TITLE} title={PRESENT_KEYS_TITLE}>
            <KeyboardIcon className="size-4" />
          </button>
        </div>
      )}
      {ink.pen.active && !audienceView && <InkBar ink={ink} theme={theme} keep={keepInk} keeping={keeping} />}
      {role === "presenter" ? (
        <Presenter file={file} slides={slides} at={at} stepsAt={stepsAt} options={options} title={title} go={go} timer={timer} setTimer={setTimer} cursor={cursor} point={setCursor} blank={blank} ink={inkLayer} drafts={drafts} />
      ) : (
        <>
          <Stage
            step={audienceView ? (by) => forward(by > 0 ? "next-step" : "previous-step") : stepBy}
            slide={audienceView ? (by) => forward(by > 0 ? "next-slide" : "previous-slide") : (by) => go(slideAway(at, by, count))}
            motion={motion}
          >
            {leaving && (
              <div key={`leaving-${leaving.key}`} className={`${LAYER} present-out-${leaving.motion}`}>
                <SlideImage file={file} slide={leaving.slide} options={{ ...options, step: leaving.step }} alt="" testId="slide-leaving" />
              </div>
            )}
            <div key={motion === "none" ? SHOWN_LAYER : `${slide.id}@${at.step}`} className={`${LAYER} present-in-${motion}`}>
              <SlideImage file={file} slide={slide} options={shownOptions} alt={title} />
            </div>
            {upcoming.map((position) => (
              <SlideImage key={`${position.slide}@${position.step}`} file={file} slide={slides[position.slide]!} options={{ ...options, step: pictureStep(position, stepsAt) }} alt="" hidden />
            ))}
            {inkLayer}
            {audienceView && <LaserDot cursor={cursor} />}
          </Stage>
          {!audienceView && (
            <div className="flex shrink-0 justify-center gap-2 p-1 pointer-fine:hidden">
              <button type="button" className="media-action text-white" disabled={at.slide === 0 && at.step === 0} onClick={() => stepBy(-1)} aria-label={PREVIOUS}>
                <ChevronLeftIcon className="size-5" />
              </button>
              <button type="button" className="media-action text-white" disabled={atEnd} onClick={() => stepBy(1)} aria-label={NEXT}>
                <ChevronRightIcon className="size-5" />
              </button>
            </div>
          )}
        </>
      )}
      {strip && !audienceView && (
        <nav ref={setStripView} aria-label={SLIDES} className="flex shrink-0 gap-2 overflow-x-auto p-2" data-testid="slide-strip">
          <NearRoot.Provider value={stripView}>
            {slides.map((each, index) => (
              <NearSlide key={each.id} current={index === at.slide} className="flex h-20 shrink-0 flex-col items-center rounded border border-white/30 p-1 text-xs aria-[current=true]:border-white" go={() => go(jumpTo(index, count))}>
                {(near) => (
                  <>
                    <SlideImage file={file} slide={each} options={{ theme, pixels: STRIP_PIXELS }} alt="" className="min-h-0 flex-1 object-contain" deferred={!near} turn={stripTurns.run} />
                    {slidePosition(index, count)}
                  </>
                )}
              </NearSlide>
            ))}
          </NearRoot.Provider>
        </nav>
      )}
      {layer === "overview" && <Overview file={file} slides={slides} options={{ theme, pixels: OVERVIEW_PIXELS }} selected={selected} turn={stripTurns.run} grid={grid} open={openSlide} />}
      {layer === "go-to" && <GoTo labels={slides.map((each, index) => `${index + 1} ${slideTitle(each.name, index)}`)} go={openSlide} close={() => setLayer(null)} />}
      {help && <KeyHelp close={() => setHelp(false)} />}
      {blank !== null && role !== "presenter" && (
        <div className={`absolute inset-0 z-30 ${blank === "black" ? "bg-black" : "bg-white"}`} data-testid="present-blank" data-blank={blank} onClick={audienceView ? undefined : () => setBlank(null)} />
      )}
      {audienceView && ended && (
        <p className="absolute inset-0 z-30 flex items-center justify-center bg-black text-sm text-white/60" role="status" data-testid="talk-ended">
          {TALK_ENDED}
        </p>
      )}
      <ConfirmAction title={LEAVE_UNSAVED_NOTES} detail={UNSAVED_NOTES_DETAIL} confirm={LEAVE_PRESENTING} onConfirm={leaveNow} open={confirmLeave} onOpenChange={setConfirmLeave} testId="leave-unsaved-notes" />
    </div>,
    document.body
  )
}
