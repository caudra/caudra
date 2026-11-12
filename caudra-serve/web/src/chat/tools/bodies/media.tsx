import { FileLink } from "@/chat/file-link"
import type { BodyProps, OutputOf } from "@/chat/tools/bodies/kit"
import { outputMedia } from "@/media/model"
import { MediaRow } from "@/media/row"

export function ImageBody({ value }: BodyProps<OutputOf<"Image">>) {
  return (
    <figure>
      <MediaRow item={outputMedia({ Image: value })[0]} />
      <figcaption>{value.text}</figcaption>
    </figure>
  )
}

export function SavedImageBody({ value }: BodyProps<OutputOf<"SavedImage">>) {
  return (
    <>
      <MediaRow item={outputMedia({ SavedImage: value })[0]} />
      <FileLink path={value.path} />
      <p>{value.text}</p>
      {value.generated && <p>Generated with {value.generated.model}</p>}
    </>
  )
}

export function HtmlBody({ value }: BodyProps<OutputOf<"HtmlRender">>) {
  return <MediaRow item={outputMedia({ HtmlRender: value })[0]} />
}
