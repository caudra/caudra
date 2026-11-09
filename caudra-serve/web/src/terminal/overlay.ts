import type { IDecoration, IMarker, Terminal } from "@xterm/xterm"

import type { Shown } from "@/terminal/predict"

export const PREDICTION_CLASS = "terminal-prediction"
export const UNDERLINED_CLASS = "terminal-prediction-underlined"

/** Draws predictions over a terminal's screen as decorations, never into
 * its buffer, so the shell's output is all the buffer ever holds. */
export class PredictionOverlay {
  private drawn: { marker: IMarker; decoration: IDecoration | undefined }[] = []
  private key = ""
  private readonly xterm: Terminal

  constructor(xterm: Terminal) {
    this.xterm = xterm
  }

  draw(cells: Shown[]) {
    const key = JSON.stringify(cells)
    if (key === this.key) {
      return
    }
    this.key = key
    this.clear()
    const buffer = this.xterm.buffer.active
    const cursorLine = buffer.baseY + buffer.cursorY
    for (const cell of cells) {
      const marker = this.xterm.registerMarker(cell.y - cursorLine)
      const decoration = this.xterm.registerDecoration({ marker, x: cell.x, width: 1, layer: "top" })
      decoration?.onRender((element) => {
        element.textContent = cell.char
        element.classList.add(PREDICTION_CLASS)
        element.classList.toggle(UNDERLINED_CLASS, cell.underline)
      })
      this.drawn.push({ marker, decoration })
    }
  }

  dispose() {
    this.clear()
  }

  private clear() {
    for (const { marker, decoration } of this.drawn) {
      decoration?.dispose()
      marker.dispose()
    }
    this.drawn = []
  }
}
