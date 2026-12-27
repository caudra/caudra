import { useId, useState } from "react"
import { ImageIcon } from "lucide-react"

import { Combobox } from "#web/components/combobox"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Sticky } from "#web/components/surfaces/sticky"
import { HelpButton } from "#web/docs/help-button"
import type { FoundImages, NodeImageModels } from "@/headless/use-image-models"
import { matchingOptions } from "@/lib/options"
import type { ImageChoice, ImageModelsReply } from "@/models/api"
import { DEFAULT_IMAGE, DEFAULT_IMAGE_VALUE, IMAGE_SERVICE_GONE, IMAGE_SOURCES, imageChoices, imageGroups, imagesNotListed, IN_USE, NO_IMAGE_SERVICE } from "@/models/form"

export const IMAGE_TITLE = "Image model"
export const IMAGE_DETAIL = "Agents on this node make and edit images with this model. A change applies to the next image."
export const IMAGE_FIELD = "Model to use"
export const IMAGE_LIST = "Image models"
export const LOADING_IMAGES = "Loading the image model…"
export const NO_IMAGE_MATCH = "No image model matches."
export const FINDING_IMAGES = "Asking the signed-in services for more models…"

/** The model the next image uses and why, or what keeps the node from making one. */
function ImageInUse({ reply, choices }: { reply: ImageModelsReply; choices: readonly ImageChoice[] }) {
  if (reply.in_use === null) {
    const signedIn = reply.choices.some((choice) => choice.login_hint === null)
    return <EmptyState icon={ImageIcon} data-testid="image-model-none">{signedIn ? IMAGE_SERVICE_GONE : NO_IMAGE_SERVICE}</EmptyState>
  }
  const { model, source } = reply.in_use
  const choice = choices.find((offered) => offered.model === model)
  return (
    <ListCard
      as="div"
      icon={ImageIcon}
      title={choice?.label ?? model}
      pills={
        <>
          {choice && <StatusPill size="sm" label={choice.backend} />}
          <StatusPill size="sm" tone="ok" label={IN_USE} />
        </>
      }
      meta={[IMAGE_SOURCES[source], choice?.price].filter(Boolean).join(" · ")}
      data-testid="image-model-in-use"
    >
      {choice?.login_hint && <p className="mt-1 text-xs text-amber-700 dark:text-amber-400">{choice.login_hint}</p>}
    </ListCard>
  )
}

/** What asking the services for more models came to, or nothing when all answered. */
function foundText(found: FoundImages): string | null {
  if (found.state === "asking") return FINDING_IMAGES
  if (found.state === "failed") return found.message
  if (found.state === "idle" || found.available.failures.length === 0) return null
  return found.available.failures.map(({ backend, reason }) => imagesNotListed(backend, reason)).join(" ")
}

/** A searchable list of the image models by service, which saves a pick at once. */
function ImagePicker({ images, picked, choices }: { images: NodeImageModels; picked: string | null; choices: readonly ImageChoice[] }) {
  const id = useId()
  const [query, setQuery] = useState<string | null>(null)
  const label = picked === null ? DEFAULT_IMAGE : (choices.find((choice) => choice.model === picked)?.label ?? picked)
  const groups = imageGroups(choices)
  const status = matchingOptions(groups, query ?? "").length === 0 ? NO_IMAGE_MATCH : foundText(images.found)
  return (
    <div className="flex flex-col gap-1 text-sm sm:max-w-md">
      <label htmlFor={id} className="font-medium">{IMAGE_FIELD}</label>
      <Combobox
        id={id}
        strict
        value={query ?? label}
        placeholder={label}
        current={picked ?? DEFAULT_IMAGE_VALUE}
        groups={groups}
        listLabel={IMAGE_LIST}
        onType={setQuery}
        onPick={(model) => void images.pick(model === DEFAULT_IMAGE_VALUE ? null : model)}
        onOpen={() => {
          setQuery("")
          void images.find()
        }}
        onClose={() => setQuery(null)}
        aria-describedby={`${id}-status`}
        className="pointer-coarse:min-h-11"
        data-testid="image-model-field"
      />
      <span id={`${id}-status`} role="status" className="text-xs wrap-anywhere text-muted-foreground" data-testid="image-model-status">{status}</span>
    </div>
  )
}

/** The model a node makes images with: the one in use, and a field that picks another. */
export function ImageModelSection({ images, canPick }: { images: NodeImageModels; canPick: boolean }) {
  const heading = useId()
  const { view, found, failure } = images
  const choices = view.state === "ready" ? imageChoices(view.reply, found.state === "listed" ? found.available : null) : []
  return (
    <section aria-labelledby={heading} className="flex flex-col gap-2" data-testid="models-images">
      <Sticky className="-mx-4 -my-1 flex items-center gap-1 px-4 py-1">
        <h2 id={heading} className="font-medium">{IMAGE_TITLE}</h2>
        <HelpButton topic="image-endpoints" label={IMAGE_TITLE} className="pointer-coarse:size-11" />
      </Sticky>
      <p className="text-sm text-muted-foreground">{IMAGE_DETAIL}</p>
      {failure && <Notice tone="danger" role="alert" data-testid="image-model-failed">{failure}</Notice>}
      {view.state === "loading" && <p role="status" className="text-muted-foreground">{LOADING_IMAGES}</p>}
      {view.state === "failed" && <Notice tone="danger" role="alert" data-testid="image-models-unreadable">{view.message}</Notice>}
      {view.state === "ready" && (
        <>
          <div aria-live="polite"><ImageInUse reply={view.reply} choices={choices} /></div>
          {canPick && <ImagePicker images={images} picked={view.reply.picked} choices={choices} />}
        </>
      )}
    </section>
  )
}
