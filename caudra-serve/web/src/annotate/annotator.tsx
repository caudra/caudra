import { lazy, Suspense } from "react"
import { toast } from "sonner"

import type { ImageAttachment } from "@/composer/draft"
import { MARKS_FAILED, withMarks } from "./render"

const Editor = lazy(() => import("./editor"))

/** Edits the marks on `image`, then hands `save` the image with them drawn in. The editor stays
 * open when drawing fails or `save` refuses, so no mark is lost. */
export function Annotator({
  image,
  title,
  confirmLabel,
  save,
  close
}: {
  image: ImageAttachment
  title: string
  confirmLabel: string
  save: (image: ImageAttachment) => boolean
  close: () => void
}) {
  return (
    <Suspense fallback={null}>
      <Editor
        title={title}
        image={image.marks?.original ?? image}
        initial={image.marks?.list ?? []}
        confirmLabel={confirmLabel}
        onCancel={close}
        onConfirm={(list) =>
          void withMarks(image, list).then(
            (marked) => {
              if (save(marked)) close()
            },
            (error: unknown) => toast.error(error instanceof Error ? error.message : MARKS_FAILED)
          )
        }
      />
    </Suspense>
  )
}
