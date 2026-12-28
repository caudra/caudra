import { useLayoutEffect, useRef, useState, type RefObject } from "react"
import { LayoutGridIcon, ListIcon } from "lucide-react"

import { NearRoot } from "#web/chat/near"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { Toggle } from "#web/components/ui/toggle"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { choiceSetting } from "#web/lib/choice-setting"
import { ARTIFACT_GROUPS, filterArtifacts, groupOf, type Artifact, type ArtifactFilter, type ArtifactGroup } from "@/media/artifacts"
import { MEDIA_CAPABILITIES } from "@/media/model"
import { ArtifactThumbnail } from "./artifact-thumbnail"

export const ARTIFACTS = "Artifacts"
export const NO_ARTIFACTS = "Pages, images, and files from this conversation show here."
export const ONLY_VIEWED = "The agent has only viewed files here so far."
export const SHOW_VIEWED = "Show viewed files"
export const NONE_MATCH = "No artifacts match."
export const SEARCH_ARTIFACTS = "Search artifacts"
/** The most artifacts a gallery shows without a search box. */
const UNSEARCHED = 12
const GROUP_LABELS: Record<ArtifactGroup, string> = { made: "Made", attached: "Attached", viewed: "Viewed" }
const layoutSetting = choiceSetting("caudra-artifacts-layout", ["grid", "list"], "grid")

/** Where the gallery was when an artifact opened from it: how far it had scrolled, and the artifact
 * to give the focus back to. */
export type GalleryPlace = { top: number; artifact: string | null }

/** Every artifact of the session `filter` keeps, the one changed last first, with a picture of each. */
export function ArtifactGallery({
  artifacts,
  unseen,
  filter,
  setFilter,
  place,
  open
}: {
  artifacts: readonly Artifact[]
  unseen: readonly string[]
  filter: ArtifactFilter
  setFilter: (filter: ArtifactFilter) => void
  place: RefObject<GalleryPlace>
  open: (artifact: Artifact) => void
}) {
  const layout = layoutSetting.use()
  const [scroller, setScroller] = useState<HTMLElement | null>(null)
  const tiles = useRef<HTMLUListElement>(null)
  const shown = filterArtifacts(artifacts, filter)
  const counts = ARTIFACT_GROUPS.map((group) => ({ group, count: artifacts.filter((artifact) => groupOf(artifact) === group).length })).filter(({ count }) => count > 0)
  const onlyViewed = counts.length === 1 && counts[0].group === "viewed" && !filter.groups.includes("viewed")
  useLayoutEffect(() => {
    if (!scroller) return
    const { top, artifact } = place.current
    scroller.scrollTop = top
    const tile = [...(tiles.current?.querySelectorAll<HTMLElement>("[data-artifact]") ?? [])].find((button) => button.dataset.artifact === artifact)
    tile?.focus({ preventScroll: true })
    tile?.scrollIntoView({ block: "nearest" })
    place.current.artifact = null
  }, [scroller, place])
  if (artifacts.length === 0) return <p className="media-placeholder">{NO_ARTIFACTS}</p>
  const toggle = (group: ArtifactGroup, on: boolean) =>
    setFilter({ ...filter, groups: ARTIFACT_GROUPS.filter((each) => (each === group ? on : filter.groups.includes(each))) })
  return (
    <>
      <div className="flex shrink-0 flex-wrap items-center gap-2 border-b px-3 py-2">
        <div role="group" aria-label="Show" className="flex flex-wrap gap-1">
          {counts.map(({ group, count }) => (
            <Toggle key={group} variant="outline" size="sm" className="rounded-full data-[state=on]:border-primary pointer-coarse:h-11" pressed={filter.groups.includes(group)} onPressedChange={(on) => toggle(group, on)}>
              {GROUP_LABELS[group]} <span className="text-muted-foreground tabular-nums">{count}</span>
            </Toggle>
          ))}
        </div>
        <ToggleGroup aria-label="Layout" type="single" size="sm" className="ml-auto" value={layout} onValueChange={(next) => next && layoutSetting.set(next as typeof layout)}>
          <ToggleGroupItem value="grid" aria-label="Grid" title="Grid" className="pointer-coarse:size-11"><LayoutGridIcon /></ToggleGroupItem>
          <ToggleGroupItem value="list" aria-label="List" title="List" className="pointer-coarse:size-11"><ListIcon /></ToggleGroupItem>
        </ToggleGroup>
        {artifacts.length > UNSEARCHED && (
          <Input type="search" className="h-8 basis-full pointer-coarse:h-11" aria-label={SEARCH_ARTIFACTS} placeholder={SEARCH_ARTIFACTS} value={filter.query} onChange={(event) => setFilter({ ...filter, query: event.target.value })} />
        )}
      </div>
      <NearRoot value={scroller}>
        <div ref={setScroller} className="min-h-0 flex-1 overflow-y-auto overscroll-contain p-3" onScroll={(event) => (place.current.top = event.currentTarget.scrollTop)}>
          {shown.length > 0 ? (
            <ul ref={tiles} aria-label={ARTIFACTS} className={layout === "grid" ? "grid grid-cols-[repeat(auto-fill,minmax(min(11rem,100%),1fr))] gap-3" : "flex flex-col gap-1"}>
              {shown.map((artifact) => (
                <Tile key={artifact.id} artifact={artifact} isNew={unseen.includes(artifact.id)} list={layout === "list"} open={() => open(artifact)} />
              ))}
            </ul>
          ) : (
            <div className="media-placeholder gap-3">
              {onlyViewed ? ONLY_VIEWED : NONE_MATCH}
              {onlyViewed && <Button variant="outline" size="sm" onClick={() => toggle("viewed", true)}>{SHOW_VIEWED}</Button>}
            </div>
          )}
        </div>
      </NearRoot>
    </>
  )
}

/** The whole tile opens the artifact, though the button covers only its words, since a picture may
 * hold a page. */
function Tile({ artifact, isNew, list, open }: { artifact: Artifact; isNew: boolean; list: boolean; open: () => void }) {
  const { id, title, kind, versions } = artifact
  const { item, origins } = versions[versions.length - 1]
  return (
    <li className={`group relative min-w-0 overflow-hidden rounded-lg border bg-card has-[:focus-visible]:outline-2 has-[:focus-visible]:outline-ring hover:border-foreground/30 ${list ? "flex items-center" : ""}`}>
      <ArtifactThumbnail key={`${versions.length}:${origins.length}`} item={item} className={list ? "artifact-thumbnail-small" : "aspect-4/3 w-full border-b"} />
      <button
        data-artifact={id}
        className="flex w-full min-w-0 items-center gap-2 px-3 py-2 text-left outline-none! after:absolute after:inset-0"
        onClick={open}
      >
        <span className="min-w-0 flex-1">
          <span className="block truncate text-sm" title={title}>{title}</span>
          <span className="block truncate text-xs text-muted-foreground">
            {MEDIA_CAPABILITIES[kind].label}
            {versions.length > 1 ? ` · ${versions.length} versions` : ""}
          </span>
        </span>
        {isNew && <span role="img" aria-label="New" title="New" className="size-2 shrink-0 rounded-full bg-primary" />}
      </button>
    </li>
  )
}
