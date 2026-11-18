// Use the same glyph as the web for the same action.
import ArchiveIcon from "lucide-react-native/icons/archive"
import ArrowUpIcon from "lucide-react-native/icons/arrow-up"
import BotIcon from "lucide-react-native/icons/bot"
import BrainIcon from "lucide-react-native/icons/brain"
import CameraIcon from "lucide-react-native/icons/camera"
import CheckIcon from "lucide-react-native/icons/check"
import ClipboardListIcon from "lucide-react-native/icons/clipboard-list"
import CpuIcon from "lucide-react-native/icons/cpu"
import FileDiffIcon from "lucide-react-native/icons/file-diff"
import GaugeIcon from "lucide-react-native/icons/gauge"
import GitBranchIcon from "lucide-react-native/icons/git-branch"
import HandIcon from "lucide-react-native/icons/hand"
import ImageIcon from "lucide-react-native/icons/image"
import ListOrderedIcon from "lucide-react-native/icons/list-ordered"
import MessageCircleQuestionIcon from "lucide-react-native/icons/message-circle-question-mark"
import MessageSquareIcon from "lucide-react-native/icons/message-square"
import MessageSquarePlusIcon from "lucide-react-native/icons/message-square-plus"
import MonitorIcon from "lucide-react-native/icons/monitor"
import PaperclipIcon from "lucide-react-native/icons/paperclip"
import PinIcon from "lucide-react-native/icons/pin"
import SearchIcon from "lucide-react-native/icons/search"
import SettingsIcon from "lucide-react-native/icons/settings"
import SquareIcon from "lucide-react-native/icons/square"
import SquareCheckIcon from "lucide-react-native/icons/square-check"
import SquareDotIcon from "lucide-react-native/icons/square-dot"
import SquareTerminalIcon from "lucide-react-native/icons/square-terminal"
import SquareXIcon from "lucide-react-native/icons/square-x"
import TargetIcon from "lucide-react-native/icons/target"
import WrenchIcon from "lucide-react-native/icons/wrench"
import XIcon from "lucide-react-native/icons/x"

import type { TodoStatus } from "@/chat/todos/model"
import type { LucideIcon } from "lucide-react-native"

export const icons = {
  send: ArrowUpIcon,
  stop: SquareIcon,
  attach: PaperclipIcon,
  camera: CameraIcon,
  photos: ImageIcon,
  queue: ListOrderedIcon,
  next: ArrowUpIcon,
  guide: MessageSquareIcon,
  usage: GaugeIcon,
  changes: GitBranchIcon,
  diff: FileDiffIcon,
  terminal: SquareTerminalIcon,
  follow: PinIcon,
  model: CpuIcon,
  effort: BrainIcon,
  plan: ClipboardListIcon,
  build: WrenchIcon,
  permissionMode: HandIcon,
  goal: TargetIcon,
  autopilot: BotIcon,
  settings: SettingsIcon,
  server: MonitorIcon,
  search: SearchIcon,
  archive: ArchiveIcon,
  pin: PinIcon,
  newSession: MessageSquarePlusIcon,
  approve: CheckIcon,
  deny: XIcon,
  question: MessageCircleQuestionIcon,
  subagent: BotIcon,
  shell: SquareTerminalIcon,
  todo: {
    pending: SquareIcon,
    in_progress: SquareDotIcon,
    completed: SquareCheckIcon,
    cancelled: SquareXIcon,
  } satisfies Record<TodoStatus, LucideIcon>,
} as const
