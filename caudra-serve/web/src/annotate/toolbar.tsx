import type { ComponentType, ReactNode } from "react"
import {
  BrushCleaningIcon,
  EraserIcon,
  HashIcon,
  HighlighterIcon,
  KeyboardIcon,
  MousePointer2Icon,
  MoveUpRightIcon,
  PencilIcon,
  Redo2Icon,
  SquareIcon,
  Trash2Icon,
  TypeIcon,
  Undo2Icon
} from "lucide-react"

import { Button } from "#web/components/ui/button"
import { DialogTitle } from "#web/components/ui/dialog"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger
} from "#web/components/ui/dropdown-menu"
import { COLOR_KEYS, MAC, ariaKeys, editorKey, keyLabel, keysOf, keyTitle, shortcutText, type EditorAction } from "./keys"
import { MARK_COLORS, MARK_SIZES, type MarkColor, type MarkSizeName, type MarkStyle, type Tool } from "@/annotate/marks"

export type EditorTool = Tool | "select" | "eraser"
const TOOLS: { tool: EditorTool; action: EditorAction; Icon: ComponentType }[] = [
  { tool: "select", action: "tool-select", Icon: MousePointer2Icon },
  { tool: "rect", action: "tool-rect", Icon: SquareIcon },
  { tool: "arrow", action: "tool-arrow", Icon: MoveUpRightIcon },
  { tool: "pen", action: "tool-pen", Icon: PencilIcon },
  { tool: "text", action: "tool-text", Icon: TypeIcon },
  { tool: "marker", action: "tool-marker", Icon: HashIcon },
  { tool: "eraser", action: "tool-eraser", Icon: EraserIcon }
]
export const TOOL_ACTIONS = Object.fromEntries(TOOLS.map(({ tool, action }) => [action, tool])) as Partial<
  Record<EditorAction, EditorTool>
>
const COLORS = Object.keys(MARK_COLORS) as MarkColor[]
export const SIZES = Object.keys(MARK_SIZES) as MarkSizeName[]
/** The thickness of a size's sample line at medium. */
const SIZE_SAMPLE_PX = 3

function SizeSample({ size }: { size: MarkSizeName }) {
  return <span className="annotate-size-sample" style={{ height: SIZE_SAMPLE_PX * MARK_SIZES[size].scale }} />
}

/** The key a control shows in its corner. */
function KeyHint({ keys }: { keys: string }) {
  return (
    <span className="annotate-key" aria-hidden="true">
      {keyLabel(keys, MAC)}
    </span>
  )
}

export function ActionButton({
  action,
  run,
  pressed,
  children
}: {
  action: EditorAction
  /** Absent while there is nothing to act on. */
  run?: () => void
  /** Set for a toggle. */
  pressed?: boolean
  children: ReactNode
}) {
  return (
    <Button
      variant="ghost"
      size="icon"
      className="annotate-button"
      aria-label={editorKey(action).label}
      aria-pressed={pressed}
      aria-keyshortcuts={ariaKeys(action, MAC)}
      title={keyTitle(action, MAC)}
      disabled={!run}
      onClick={run}
    >
      {children}
    </Button>
  )
}

export type ToolbarProps = {
  title: string
  tool: EditorTool
  onTool: (tool: EditorTool) => void
  style: MarkStyle
  onStyle: (update: Partial<MarkStyle>) => void
  /** Whether boxes take a highlight fill. */
  fill: boolean
  onFill: () => void
  /** Whether Q, W, E and R pick a color now. */
  picking: boolean
  onUndo?: () => void
  onRedo?: () => void
  onDelete?: () => void
  onClear?: () => void
  onHelp: () => void
  children: ReactNode
}

/** The editor's tools, style and edit controls, each titled with its keys. `children` are the
 * dialog's own actions. */
export function Toolbar({
  title,
  tool,
  onTool,
  style,
  onStyle,
  fill,
  onFill,
  picking,
  onUndo,
  onRedo,
  onDelete,
  onClear,
  onHelp,
  children
}: ToolbarProps) {
  return (
    <div className="annotate-toolbar">
      <DialogTitle className="annotate-title">{title}</DialogTitle>
      <div role="group" aria-label="Tools" className="annotate-group">
        {TOOLS.map(({ tool: choice, action, Icon }) => (
          <Button
            key={choice}
            variant="ghost"
            size="icon"
            className="annotate-button"
            aria-label={editorKey(action).label}
            aria-pressed={tool === choice}
            aria-keyshortcuts={ariaKeys(action, MAC)}
            title={keyTitle(action, MAC)}
            onClick={() => onTool(choice)}
          >
            <Icon />
            <KeyHint keys={keysOf(editorKey(action), MAC)[0]} />
          </Button>
        ))}
      </div>
      <div role="group" aria-label="Colors" className="annotate-group" data-picking={picking || undefined}>
        {COLORS.map((choice) => (
          <Button
            key={choice}
            variant="ghost"
            size="icon"
            className="annotate-button"
            aria-label={MARK_COLORS[choice].label}
            aria-pressed={style.color === choice}
            title={`${MARK_COLORS[choice].label} (${keyLabel("s", MAC)}, then ${keyLabel(COLOR_KEYS[choice], MAC)})`}
            onClick={() => onStyle({ color: choice })}
          >
            <span className="annotate-swatch" style={{ background: MARK_COLORS[choice].fill }} />
            {picking && <KeyHint keys={COLOR_KEYS[choice]} />}
          </Button>
        ))}
      </div>
      <DropdownMenu modal={false}>
        <DropdownMenuTrigger asChild>
          <Button
            variant="ghost"
            size="icon"
            className="annotate-button"
            aria-label={`Size: ${MARK_SIZES[style.size].label}`}
            aria-keyshortcuts={`${ariaKeys("size-down", MAC)} ${ariaKeys("size-up", MAC)}`}
            title={`Size (${shortcutText("size-down", MAC)} or ${shortcutText("size-up", MAC)})`}
          >
            <SizeSample size={style.size} />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent aria-label="Size">
          <DropdownMenuRadioGroup value={style.size} onValueChange={(value) => onStyle({ size: value as MarkSizeName })}>
            {SIZES.map((choice) => (
              <DropdownMenuRadioItem key={choice} value={choice} className="annotate-size-item">
                <SizeSample size={choice} />
                {MARK_SIZES[choice].label}
              </DropdownMenuRadioItem>
            ))}
          </DropdownMenuRadioGroup>
        </DropdownMenuContent>
      </DropdownMenu>
      <ActionButton action="fill" run={onFill} pressed={fill}>
        <HighlighterIcon />
      </ActionButton>
      <ActionButton action="undo" run={onUndo}>
        <Undo2Icon />
      </ActionButton>
      <ActionButton action="redo" run={onRedo}>
        <Redo2Icon />
      </ActionButton>
      <ActionButton action="delete" run={onDelete}>
        <Trash2Icon />
      </ActionButton>
      <ActionButton action="clear" run={onClear}>
        <BrushCleaningIcon />
      </ActionButton>
      <span className="annotate-help-button">
        <ActionButton action="help" run={onHelp}>
          <KeyboardIcon />
        </ActionButton>
      </span>
      <span className="annotate-actions">{children}</span>
    </div>
  )
}
