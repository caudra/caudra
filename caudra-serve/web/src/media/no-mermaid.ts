/** Why a drawing turns no Mermaid code into shapes. */
export const NO_MERMAID = "This build of the drawing editor leaves Mermaid out."

/** Stands in for `@excalidraw/mermaid-to-excalidraw`, which the build leaves out of the drawing
 * editor: the pinned Excalidraw then pastes Mermaid code as text. */
export async function parseMermaidToExcalidraw(): Promise<never> {
  throw new Error(NO_MERMAID)
}
