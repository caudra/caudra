import type { ComponentType } from "react"

import type { BinarySideName, BinarySource } from "#web/binary/source"
import { choiceSetting, type ChoiceSetting } from "#web/lib/choice-setting"
import { previewKind, type PreviewKind } from "@/media/model"

/** The file kinds whose diff draws its sides: images, workbooks, drawings, and PDFs. */
export type VisualKindName = "image" | "sheet" | "drawing" | "pdf"
export const DIFF_MODES = ["visual", "summary", "source", "hex"] as const
export type DiffMode = (typeof DIFF_MODES)[number]
export const DIFF_MODE_LABELS: Record<DiffMode, string> = { visual: "Visual", summary: "Summary", source: "Source", hex: "Hex" }
const MODE_KEY = "caudra-diff-view-"
/** The preview kinds that draw as each visual kind. */
const VISUAL_KINDS: Partial<Record<PreviewKind, VisualKindName>> = { image: "image", svg: "image", sheet: "sheet", drawing: "drawing", pdf: "pdf" }

/** Both sides of a diff, null where the file is absent. */
export type Sides<Side> = Record<BinarySideName, Side | null>

export type VisualProps<Side, Changes, Options> = {
  source: BinarySource
  sides: Sides<Side>
  changes: Changes
  options: Options
  setOptions: (options: Options) => void
}

/** What a file kind brings to its Visual diff: a side read into what it compares, or an error
 * saying why not, as past the limits its viewer opens files under; what changed between the sides
 * under the view's `options`; and the view. */
export interface VisualKind<Side, Changes, Options = undefined> {
  load(source: BinarySource, side: BinarySideName, signal: AbortSignal): Promise<Side>
  release?(side: Side): void
  options: Options
  compare(sides: Sides<Side>, options: Options, signal: AbortSignal): Promise<Changes>
  View: ComponentType<VisualProps<Side, Changes, Options>>
}

/** The visual kind the path or either side's content type calls for, or null for a file whose
 * diff is text or bytes alone. */
export function visualKindOf(path: string, contentTypes: readonly (string | undefined)[] = []): VisualKindName | null {
  for (const kind of [previewKind({ filename: path }), ...contentTypes.map(contentType => contentType ? previewKind({ contentType }) : null)]) {
    const visual = kind && VISUAL_KINDS[kind]
    if (visual) return visual
  }
  return null
}

const MODE_SETTINGS: Record<VisualKindName, ChoiceSetting<DiffMode>> = {
  image: choiceSetting(`${MODE_KEY}image`, DIFF_MODES, "visual"),
  sheet: choiceSetting(`${MODE_KEY}sheet`, DIFF_MODES, "visual"),
  drawing: choiceSetting(`${MODE_KEY}drawing`, DIFF_MODES, "visual"),
  pdf: choiceSetting(`${MODE_KEY}pdf`, DIFF_MODES, "visual"),
}
const useImageMode = MODE_SETTINGS.image.use
const useSheetMode = MODE_SETTINGS.sheet.use
const useDrawingMode = MODE_SETTINGS.drawing.use
const usePdfMode = MODE_SETTINGS.pdf.use

/** The mode this browser last chose for diffs of `kind`, Visual until one is chosen, and its
 * setter. Each kind's hook runs on every render, so a kind changing never changes their order. */
export function useDiffMode(kind: VisualKindName): [DiffMode, (mode: DiffMode) => void] {
  const modes: Record<VisualKindName, DiffMode> = { image: useImageMode(), sheet: useSheetMode(), drawing: useDrawingMode(), pdf: usePdfMode() }
  return [modes[kind], MODE_SETTINGS[kind].set]
}

/** Chooses `mode` for diffs of `kind`, as the toggle does. */
export const setDiffMode = (kind: VisualKindName, mode: DiffMode) => MODE_SETTINGS[kind].set(mode)
