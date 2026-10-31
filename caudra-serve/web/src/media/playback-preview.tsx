import { Download } from "./download"
import type { FileMedia } from "./model"

export default function PlaybackPreview({ item }: { item: FileMedia }) {
  return (
    <section
      className="flex min-h-0 flex-1 flex-col items-center justify-center gap-4 overflow-auto p-4"
      aria-label={`${item.kind === "audio" ? "Audio" : "Video"} preview`}
    >
      {item.kind === "audio" ? (
        <audio controls preload="none" className="w-full max-w-lg" aria-label={item.title} />
      ) : (
        <video
          controls
          playsInline
          preload="none"
          className="max-h-80 w-full bg-muted"
          aria-label={item.title}
        />
      )}
      <p className="max-w-md text-center text-sm text-muted-foreground">
        Playback is not available with this server. Download the file to play it on your device.
      </p>
      <Download source={item.source} title={item.title} />
    </section>
  )
}
