import { slideSteps } from "#web/media/drawing-export"
import { printDeck, type PrintedPage, type PrintOptions } from "#web/media/drawing-print"

/** Where the page reads the deck it prints, which the browser that loads it answers. */
const DECK_URL = "/deck.json"
const READY = "true"
const FAILED = "error"
const ERROR_ID = "print-error"

declare global {
  interface Window {
    /** The pages printed, or why printing failed, once `data-ready` is set on the root element. */
    caudraPrint?: { pages: PrintedPage[] } | { error: string }
  }
}

/** Prints the deck the browser hands it as `{ text, options }`, then says it is ready on the root
 * element, or why it failed. */
async function print(): Promise<void> {
  const root = document.documentElement
  try {
    const response = await fetch(DECK_URL)
    const { text, options } = (await response.json()) as { text: string; options: PrintOptions }
    window.caudraPrint = { pages: await printDeck(document, text, options, slideSteps) }
    root.dataset.ready = READY
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error)
    window.caudraPrint = { error: message }
    const shown = document.createElement("p")
    shown.id = ERROR_ID
    shown.textContent = message
    document.body.replaceChildren(shown)
    root.dataset.ready = FAILED
  }
}

void print()
