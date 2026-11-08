import { useEffect, useMemo, useRef, useState } from "react"
import { parsePatchFiles, type FileDiffMetadata, type FileContents } from "@pierre/diffs"

import { Button } from "@/components/ui/button"
import { BoundedText } from "@/chat/tool-card"
import { useSmallScreen } from "@/hooks/use-mobile"
import { NoncedFileDiff } from "@/lib/pierre-csp"

const MAX_DIFF_CHARS = 256 * 1024

type DiffInput =
  | { fileDiff: FileDiffMetadata; oldFile?: never; newFile?: never }
  | { fileDiff?: never; oldFile: FileContents; newFile: FileContents }

function DiffView({ fileDiff, oldFile, newFile, split }: DiffInput & { split: boolean }) {
  const host = useRef<HTMLDivElement>(null)
  const [error, setError] = useState<string | null>(null)
  useEffect(() => {
    if (!host.current) return
    const diff = new NoncedFileDiff({
      diffStyle: split ? "split" : "unified",
      lineDiffType: "word",
      overflow: "scroll",
      disableFileHeader: true,
      theme: { dark: "github-dark", light: "github-light" },
      themeType: document.documentElement.classList.contains("dark") ? "dark" : "light",
      tokenizeMaxLineLength: 2000
    })
    const observer = new MutationObserver(() =>
      diff.setThemeType(document.documentElement.classList.contains("dark") ? "dark" : "light")
    )
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] })
    try {
      diff.render(
        fileDiff
          ? { fileDiff, containerWrapper: host.current }
          : { oldFile, newFile, containerWrapper: host.current }
      )
      setError(null)
    } catch (error) {
      setError(error instanceof Error ? error.message : "Could not render this diff.")
    }
    return () => {
      observer.disconnect()
      diff.cleanUp()
    }
  }, [fileDiff, oldFile, newFile, split])
  return (
    <>
      {error && <p role="alert">{error}</p>}
      <div ref={host} />
    </>
  )
}

export default function PierreDiff({
  path,
  before,
  after,
  patch
}: {
  path: string
  before?: string
  after?: string
  patch?: string
}) {
  const smallScreen = useSmallScreen()
  const [wantSplit, setSplit] = useState(false)
  const split = wantSplit && !smallScreen
  const parsed = useMemo(() => {
    if (!patch || patch.length > MAX_DIFF_CHARS) return null
    try {
      return parsePatchFiles(
        patch.startsWith("@@") ? `--- a/${path}\n+++ b/${path}\n${patch}` : patch
      )
    } catch {
      return null
    }
  }, [path, patch])
  const oldFile = useMemo(() => ({ name: path, contents: before ?? "" }), [path, before])
  const newFile = useMemo(() => ({ name: path, contents: after ?? "" }), [path, after])
  const oversized =
    (before?.length ?? 0) + (after?.length ?? 0) + (patch?.length ?? 0) > MAX_DIFF_CHARS
  return (
    <section className="min-w-0 overflow-hidden rounded-md border" data-testid="pierre-diff">
      <div className="flex items-center justify-between gap-2 bg-muted/50 px-2 text-xs">
        <span className="truncate font-mono">{path}</span>
        {!smallScreen && (
          <Button variant="ghost" size="sm" onClick={() => setSplit(!split)} aria-pressed={split}>
            {split ? "Unified" : "Split"}
          </Button>
        )}
      </div>
      {oversized || (patch && !parsed?.some((entry) => entry.files.length)) ? (
        <BoundedText
          text={patch ?? after ?? ""}
          className="max-h-96 overflow-auto p-2 font-mono text-xs whitespace-pre-wrap"
        />
      ) : (
        <div className="max-h-[32rem] overflow-auto">
          {parsed ? (
            parsed
              .flatMap((entry) => entry.files)
              .map((diff, index) => <DiffView key={index} fileDiff={diff} split={split} />)
          ) : (
            <DiffView oldFile={oldFile} newFile={newFile} split={split} />
          )}
        </div>
      )}
    </section>
  )
}
