import { useId, useRef, useState, type FormEvent } from "react"
import { DownloadIcon, FileIcon, PlusIcon, Trash2Icon, UploadIcon } from "lucide-react"

import { PasteEditorBody } from "#web/composer/paste-editor-body"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"
import { Switch } from "#web/components/ui/switch"
import { Field } from "#web/env/env-sections"
import { download, uploaded } from "#web/library/files"
import { useLibraryEditor, type EditorSource, type LibraryEditor } from "@/headless/use-library-editor"
import {
  ADD,
  ADD_FILE,
  binaryFile,
  CANCEL,
  DELETE_FILE,
  DOWNLOAD,
  EXECUTABLE,
  FILE_PATH,
  FILES,
  KIND_DETAILS,
  LOADING_ENTRY,
  NAME,
  RELOAD,
  RENAME_FILE,
  SAVE,
  SAVING,
  UPLOAD,
} from "@/library/text"

const SHEET = "flex flex-col sm:max-w-5xl h-[calc(100dvh-2rem)]"

/** The files of a skill: each one to open, one to add by path or upload, and what to do with the open one. */
function SkillFiles({ editor, readOnly }: { editor: LibraryEditor; readOnly: boolean }) {
  const id = useId()
  const [adding, setAdding] = useState("")
  const [problem, setProblem] = useState<string | null>(null)
  const upload = useRef<HTMLInputElement>(null)
  const add = () => {
    const refused = editor.addFile(adding.trim())
    setProblem(refused)
    if (refused === null) setAdding("")
  }
  const take = async (files: FileList | null) => {
    for (const file of files ?? []) {
      const { content, binary } = await uploaded(file)
      setProblem(editor.addFile(file.name, content, binary))
    }
    if (upload.current) upload.current.value = ""
  }
  return (
    <div className="flex flex-col gap-2 sm:w-60 sm:shrink-0" data-testid="library-editor-files">
      <h3 className="text-sm font-medium">{FILES}</h3>
      <ul className="flex flex-col gap-0.5 overflow-y-auto">
        {editor.files.map((file) => (
          <li key={file.path}>
            <button
              type="button"
              aria-current={editor.selected?.path === file.path ? "true" : undefined}
              onClick={() => editor.select(file.path)}
              className="flex min-h-8 w-full items-center gap-2 rounded-md px-2 text-left font-mono text-xs break-all hover:bg-accent aria-[current=true]:bg-accent aria-[current=true]:font-medium pointer-coarse:min-h-11"
              data-testid="library-editor-file"
              data-path={file.path}
            >
              <FileIcon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
              {file.path}
            </button>
          </li>
        ))}
      </ul>
      {!readOnly && (
        <>
          <div className="flex gap-1">
            <Input id={`${id}-add`} aria-label={FILE_PATH} placeholder={FILE_PATH} value={adding} onChange={(event) => setAdding(event.target.value)} onKeyDown={(event) => { if (event.key === "Enter") { event.preventDefault(); add() } }} className="h-8 font-mono text-xs pointer-coarse:min-h-11" data-testid="library-editor-add-path" />
            <Button type="button" size="sm" variant="outline" onClick={add} aria-label={ADD_FILE} className="pointer-coarse:min-h-11" data-testid="library-editor-add-file"><PlusIcon /><span className="sr-only">{ADD}</span></Button>
          </div>
          <Button type="button" size="sm" variant="outline" onClick={() => upload.current?.click()} className="pointer-coarse:min-h-11" data-testid="library-editor-upload">
            <UploadIcon />{UPLOAD}
          </Button>
          <input ref={upload} type="file" multiple hidden onChange={(event) => void take(event.target.files)} data-testid="library-editor-upload-input" />
          {problem && <p className="text-xs text-destructive" role="alert" data-testid="library-editor-file-problem">{problem}</p>}
        </>
      )}
    </div>
  )
}

/** The open file's path, which a rename changes, and its download, executable switch and delete. */
function FileBar({ editor, readOnly }: { editor: LibraryEditor; readOnly: boolean }) {
  const id = useId()
  const file = editor.selected
  const [path, setPath] = useState(file?.path ?? "")
  const [problem, setProblem] = useState<string | null>(null)
  if (file === null) return null
  const rename = () => {
    const refused = editor.renameFile(file.path, path.trim())
    setProblem(refused)
  }
  return (
    <div className="flex flex-col gap-1">
      <div className="flex flex-wrap items-center gap-2">
        {readOnly ? <span className="font-mono text-xs">{file.path}</span> : (
          <Input id={`${id}-path`} aria-label={RENAME_FILE} value={path} onChange={(event) => setPath(event.target.value)} onBlur={rename} onKeyDown={(event) => { if (event.key === "Enter") { event.preventDefault(); rename() } }} className="h-8 max-w-xs font-mono text-xs pointer-coarse:min-h-11" data-testid="library-editor-path" />
        )}
        <Button type="button" size="sm" variant="ghost" onClick={() => download(file)} className="pointer-coarse:min-h-11" data-testid="library-editor-download"><DownloadIcon />{DOWNLOAD}</Button>
        {!readOnly && (
          <>
            <div className="flex items-center gap-2">
              <Switch id={`${id}-exec`} checked={file.executable} onCheckedChange={(on) => editor.setExecutable(file.path, on)} data-testid="library-editor-executable" />
              <Label htmlFor={`${id}-exec`} className="text-xs">{EXECUTABLE}</Label>
            </div>
            <Button type="button" size="sm" variant="ghost" onClick={() => editor.deleteFile(file.path)} className="text-destructive pointer-coarse:min-h-11" data-testid="library-editor-delete-file"><Trash2Icon />{DELETE_FILE}</Button>
          </>
        )}
      </div>
      {problem && <p className="text-xs text-destructive" role="alert">{problem}</p>}
    </div>
  )
}

/** The open file: text in an editor, a binary file as its size. */
function FileView({ editor, readOnly }: { editor: LibraryEditor; readOnly: boolean }) {
  const file = editor.selected
  if (file === null) return null
  if (file.binary) return <p className="text-sm text-muted-foreground" data-testid="library-editor-binary">{binaryFile(Math.floor((file.content.length * 3) / 4))}</p>
  return (
    <div className="flex min-h-64 flex-1 flex-col" data-testid="library-editor-text">
      <PasteEditorBody
        key={`${editor.generation}:${file.path}`}
        value={file.content}
        onChange={readOnly ? undefined : (text) => editor.edit(file.path, text)}
        label={file.path}
        path={file.path}
      />
    </div>
  )
}

/** Edits one skill, system prompt or command: its name, which a save renames it to, and its files, a skill's many or
 * the one of the others. A save goes against the revision read; a stale one offers to read the entry again. */
export function EntryEditor({ source, title, readOnly = false, onClose, onSaved }: { source: EditorSource; title: string; readOnly?: boolean; onClose: () => void; onSaved: (message: string) => void }) {
  const id = useId()
  const editor = useLibraryEditor(source, onSaved)
  const [checked, setChecked] = useState(false)
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    setChecked(true)
    if (await editor.save()) onClose()
  }
  const nameProblem = checked ? editor.nameProblem : null
  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose() }}>
      <DialogContent className={SHEET} data-testid="library-editor">
        <form className="contents" onSubmit={(event) => void submit(event)} noValidate>
          <DialogHeader>
            <DialogTitle>{title}</DialogTitle>
            <DialogDescription>{KIND_DETAILS[source.kind]}</DialogDescription>
          </DialogHeader>
          <DialogBody className="flex min-h-0 flex-1 flex-col gap-3">
            <Field id={`${id}-name`} label={NAME} problem={nameProblem}>
              <Input id={`${id}-name`} autoComplete="off" spellCheck={false} autoCapitalize="none" readOnly={readOnly} value={editor.name} onChange={(event) => editor.setName(event.target.value)} aria-invalid={nameProblem !== null} className="font-mono pointer-coarse:min-h-11" data-testid="library-editor-name" />
            </Field>
            {editor.state.state === "loading" && <p role="status" className="text-muted-foreground">{LOADING_ENTRY}</p>}
            {editor.state.state === "failed" && <Notice tone="danger" role="alert" data-testid="library-editor-unreadable">{editor.state.message}</Notice>}
            {editor.state.state === "ready" && (
              <div className="flex min-h-0 flex-1 gap-3 max-sm:flex-col">
                {source.kind === "skills" && <SkillFiles editor={editor} readOnly={readOnly} />}
                <div className="flex min-h-0 min-w-0 flex-1 flex-col gap-2">
                  {source.kind === "skills" && <FileBar key={`${editor.generation}:${editor.selected?.path ?? ""}`} editor={editor} readOnly={readOnly} />}
                  <FileView editor={editor} readOnly={readOnly} />
                </div>
              </div>
            )}
            {editor.problem && (
              <Notice tone="danger" role="alert" data-testid="library-editor-problem">
                <span className="whitespace-pre-wrap">{editor.problem}</span>
                {editor.stale && <Button type="button" size="sm" variant="outline" className="ml-2 pointer-coarse:min-h-11" onClick={editor.reload} data-testid="library-editor-reload">{RELOAD}</Button>}
              </Notice>
            )}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="outline" onClick={onClose} className="pointer-coarse:min-h-11">{CANCEL}</Button>
            {!readOnly && <Button type="submit" disabled={editor.saving || editor.state.state !== "ready"} className="pointer-coarse:min-h-11" data-testid="library-editor-save">{editor.saving ? SAVING : SAVE}</Button>}
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
