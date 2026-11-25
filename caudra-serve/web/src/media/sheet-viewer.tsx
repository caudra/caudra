import "@ironcalc/workbook/style.css"
import { darkThemeVariables, init, IronCalc, Model } from "@ironcalc/workbook"
import { useEffect, useState } from "react"

import { useResolvedTheme } from "#web/components/theme"
import { mediaKey, type SheetMedia } from "@/media/model"
import { loadWorkbook } from "@/media/sheet"
import { mediaError, mediaRequest } from "./client"
import { useMediaSession, useMediaTarget, useMediaWorktree, useMediaWorktreeKey } from "./context"
import { SheetGrid } from "./sheet-grid"

export const LOADING_WORKBOOK = "Loading workbook…"
export const READ_ONLY = "Read-only"
export const SHOWN_WITHOUT = "Shown without"
export const RETRY = "Retry"
const LANGUAGE = "en"

type Loaded = { key: string; serial: number; model: Model; dropped: string } | { key: string; error: string }

let engine: Promise<unknown> | null = null
let loads = 0

/** Loads the engine once per page. A load that failed is tried again by the next viewer. */
function startEngine(): Promise<unknown> {
  engine ??= init().catch((error: unknown) => {
    engine = null
    throw error
  })
  return engine
}

/** A workbook in IronCalc, read-only, with the cells the call left shown while it loads. */
export default function SheetViewer({ item }: { item: SheetMedia }) {
  const worktree = useMediaWorktree()
  const treeKey = useMediaWorktreeKey()
  const { node, instance } = useMediaTarget()
  const session = useMediaSession()
  const theme = useResolvedTheme()
  const key = mediaKey(item)
  const [attempt, setAttempt] = useState(0)
  const [loaded, setLoaded] = useState<Loaded | null>(null)
  const [root, setRoot] = useState<HTMLDivElement | null>(null)
  const model = loaded !== null && "model" in loaded ? loaded.model : null

  useEffect(() => {
    const controller = new AbortController()
    Promise.all([startEngine(), loadWorkbook(item, { tree: worktree(), node, instance, session }, mediaRequest, controller.signal)])
      .then(([, { bytes, dropped }]) => {
        if (!controller.signal.aborted) setLoaded({ key, serial: ++loads, model: Model.fromBytes(bytes, LANGUAGE), dropped })
      })
      .catch((error: unknown) => {
        if (!controller.signal.aborted) setLoaded({ key, error: mediaError(error) })
      })
    return () => controller.abort()
  }, [key, attempt, treeKey, worktree, node, instance, session])

  useEffect(() => () => model?.free(), [model])

  const current = loaded?.key === key ? loaded : null
  const status = current === null ? LOADING_WORKBOOK : "error" in current ? current.error : current.dropped ? `${SHOWN_WITHOUT} ${current.dropped}` : READ_ONLY
  return (
    <section className="flex min-h-0 flex-1 flex-col" aria-label={item.title} data-testid="sheet-viewer">
      <div className="media-toolbar">
        <span className="min-w-0 flex-1 truncate px-1 text-xs" role="status">
          {status}
        </span>
        {current !== null && "error" in current && (
          <button className="media-action" onClick={() => setAttempt((count) => count + 1)}>
            {RETRY}
          </button>
        )}
      </div>
      {current !== null && "model" in current ? (
        <div ref={setRoot} className="relative min-h-0 flex-1 overflow-hidden">
          {root && (
            <IronCalc
              key={`${current.serial}:${theme}`}
              model={current.model}
              rootContainer={root}
              canEdit={false}
              themeVariables={theme === "dark" ? darkThemeVariables : undefined}
            />
          )}
        </div>
      ) : item.preview ? (
        <div className="min-h-0 flex-1 overflow-auto p-2">
          <SheetGrid preview={item.preview} />
        </div>
      ) : (
        <p className="media-placeholder">{item.title}</p>
      )}
    </section>
  )
}
