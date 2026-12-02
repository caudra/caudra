---
title: "Documents"
description: "Ask the agent for PDFs that Typst typesets: reports, letters, invoices, CVs, slides and papers, from templates, compiled on your machine. The agent also reads, takes apart and compares PDFs, and reads Word, PowerPoint and Excel files with their tracked changes and comments."
---

[Typst](https://typst.app) is a typesetting language. A `.typ` file is plain text with markup, code and math, and Typst compiles it to a PDF. Caudra has Typst 0.15.1 built in, so you install nothing. Every compile runs on your machine.

Use it when the result you want is a PDF with a real layout: a report with a title page and a table of contents, a letter, an invoice that adds up its lines, a CV, slides, or a paper with math and a bibliography. The agent edits the `.typ` source with its file tools as it edits code, and you can review and revert those edits like any other.

Typst reads and writes no Word or PowerPoint files. The agent can [read them](#read-word-powerpoint-and-excel-files), but to change an existing `.docx` or `.pptx`, edit it in the program that made it.

## Ask for a document

Say what you want and where it goes:

```text
Write a one-page invoice in docs/invoices/ for 12 hours of consulting at 140 EUR, to Bluefin Ltd.
```

```text
Turn notes.md into a report PDF with a title page, a table of contents and the two tables as figures.
```

The agent loads the built-in [typst skill](/docs/skills/#typst), which teaches it the syntax, the fixes for common errors, and what each template holds. It works on the document through the [`typst` calls in `code`](/docs/code/#typst). Each call asks for permission as a file read or a file write would, so the [permission rules](/docs/permissions/) you set for files apply.

## How the agent builds a document

1. `typst.new` copies a template into the project, at the path the agent picks. It asks before it writes each file, and it never replaces a file.
2. The agent fills in the values at the top of the new file, such as names, dates and line items, and changes the rest of the document as you asked.
3. `typst.check` compiles the document without writing anything. It returns each error and warning with its file, line and column, and the agent fixes them.
4. `typst.preview` renders up to 8 pages as images that the model sees, so it can check for text that runs off the page, tables wider than the page, and empty pages. This step needs a model that reads images.
5. `typst.compile` writes the PDF beside the main file, such as `docs/report.pdf` for `docs/report.typ`. It can also write one PNG or SVG file per page.

The agent can also write a `.typ` file from scratch, or edit one you already have.

## Templates

Seven templates are built in: `report`, `letter`, `invoice`, `cv`, `slides`, `paper` and `math`. Each one is a complete document whose values sit in a `data` block at the top of its main file. To use one yourself, ask the agent to start a document from it, or use **Typst document…** in the [web UI](#in-the-web-ui-experimental).

### Your own templates

A template is a folder in Typst's template package format. Put your own in one of these places:

| Folder | Templates for |
|--------|---------------|
| `typst-templates/` in the [config directory](/docs/configuration/#directory-layout), such as `~/.config/caudra/typst-templates/` | every project |
| `.caudra/typst-templates/` in the project | this project |

The folder name is the template's name. A project template replaces a user template of the same name, and a user template replaces a built-in one. So a `letter` folder in `.caudra/typst-templates/` gives this project its own letter.

```text
.caudra/typst-templates/
  memo/
    typst.toml
    template/
      main.typ
      logo.svg
```

`typst.toml` describes the template:

```toml
[package]
name = "memo"
version = "0.1.0"
entrypoint = "template/main.typ"
description = "An internal memo with To, From and Subject lines and the company logo."

[template]
path = "template"
entrypoint = "main.typ"
```

`[template] path` names the folder whose files a new document gets. `entrypoint` names the file in it that becomes the new document. The other files, such as `logo.svg`, go into the same folder as the new document. If `entrypoint` is in a sub-folder, such as `src/main.typ`, the new document goes into that sub-folder too, so its imports still work. A file that is already there with the same contents, such as a logo that another document from the template uses, is left as it is. Any other file already there stops the copy. The agent and the web UI show `description` in the list of templates.

Caudra checks a template's limits when it creates a document from it: at most 64 files, at most 8 MiB in one file, and at most 32 MiB in all. Caudra reads only inside the template's folder, and refuses a link that leads out of it. The `.caudra/typst-templates/` folder must be inside the project, and the user's `typst-templates/` folder inside the config directory, even through a link. Caudra reads at most 256 user and project templates, and a `typst.toml` of at most 64 KiB.

A template Caudra cannot read is left out of the list, and `typst.templates` says why. Its name then names no template until you fix it, even when a built-in template has the same name. Copying a user or project template asks to read its files, as a file read does, and a template whose `typst.toml` a [permission rule](/docs/permissions/) denies reading is left out of the list.

## Packages

A document can import a package from [Typst Universe](https://typst.app/universe), such as `#import "@preview/cetz:0.5.3"` for drawings and diagrams. Caudra bundles no packages. The first time a call needs a package that is not in Caudra's cache, Caudra asks before it downloads the package from `packages.typst.org`. When you allow it, the same call also downloads the packages that package imports, without asking again. A [permission rule](/docs/permissions/) that asks about or denies one of those downloads still applies. Each package the document imports itself asks on its own.

Caudra keeps downloaded packages in `typst/packages/` in its [cache directory](/docs/configuration/#directory-layout), such as `~/.cache/caudra/typst/packages/` on Linux. A cached package needs no permission. Delete the folder to clear the cache.

In plan mode and in [read-only agents](/docs/permissions/#read-only-agents), Caudra downloads nothing, and a package missing from the cache is an error. To use a new package there, compile the document once in a normal session.

Packages you install for Typst yourself, such as `@local` ones in Typst's package data directory (`~/.local/share/typst/packages/` on Linux), work without a download.

## Fonts

Four font families are built in: New Computer Modern, New Computer Modern Math, Libertinus Serif and DejaVu Sans Mono. Typst also finds the fonts installed on the system or for your user, and the `.ttf`, `.otf`, `.ttc` and `.otc` files in the project's `fonts/` folder and its subfolders.

A font name that Typst cannot find is a warning, and the text falls back to another font. Caudra tells the agent to fix warnings like errors.

## Read and compare PDFs

The agent reads PDFs, yours or the ones Typst made, through the [`pdf` calls in `code`](/docs/code/#pdf):

```text
Compare contract-v1.pdf with contract-v2.pdf and list what changed on each page.
```

- `pdf.info` returns the page count, the metadata and bookmarks, and each page's size and fonts. It also marks pages that look scanned, whose words exist only in an image.
- `pdf.text` returns each page's text in the order the PDF draws it. It can add where each run of text sits on the page. A run is text on one baseline, and a line can hold several. It can also group lines into paragraphs and headings with their font and size.
- `pdf.render` shows up to 8 pages to the model as images, so it can read tables, figures, math and scanned pages. This needs a model that reads images.
- `pdf.images` writes the images on a page into a project folder as PNG or JPEG files. It asks before it writes each file, and it never replaces a file.
- `pdf.diff` pairs the pages of two PDFs by their text, so a page inserted near the start shows as one added page. For each changed pair, it lists the words taken out and put in, and boxes the areas that look different.

Each call asks for permission as a file read of each PDF would. Caudra reads a PDF in a separate process that gets 60 seconds and 2 GiB of memory, so a broken file cannot stop the session. It reads encrypted PDFs that open without a password, and refuses those that need one. `webfetch` reads PDFs from the web with the same PDF reader, also in a separate process.

## Rebuild a PDF as Typst

The agent can turn a PDF into a `.typ` document that you can edit:

```text
Rebuild quarterly-report.pdf as a Typst document I can edit.
```

It follows the `typst/from-pdf` page of the [typst skill](/docs/skills/#typst). It measures the page size, margins and fonts with `pdf.info` and `pdf.text`, and takes the wording from the PDF's text and the layout from page images. It rebuilds 2 to 4 pages at a time, compiles them, and compares them with the original through `pdf.diff` until the difference stops shrinking. Then it tells you what it approximated: fonts it replaced with built-in ones, figures it placed as images or redrew, math it read from page images, and scanned pages.

The result is close to the original, but not identical, because fonts, line breaks and spacing differ a little. A long document takes many rounds, so the agent rebuilds the first few pages and asks before it goes on. Rebuild only documents that you have the right to edit.

## Read Word, PowerPoint and Excel files

The agent reads Word (`.docx`, `.doc`), PowerPoint (`.pptx`, `.ppt`) and Excel (`.xlsx`, `.xls`) files as Markdown:

```text
Summarize the tracked changes and open comments in contract.docx.
```

`file_read` returns a converted copy of the document with line numbers, under a note that says it is for reading only. It does the same for PDFs, one section per page. `file_edit`, `file_write` and `file_apply_patch` refuse these files, because a text edit would break them, and reading the converted copy does not count as reading the file before an edit.

Caudra recognizes these files by what they hold. A PDF renamed to `.txt` still reads as a converted copy and stays read-only, and a text file named `notes.docx` stays text that the agent can edit. These tools never create a file with an Office or PDF extension, or replace one.

The [`docs` calls in `code`](/docs/code/#docs) do more:

- `docs.read` returns the document as Markdown or plain text.
- `docs.info` returns the format, the number of pages, slides or sheets, the title and author, and for a `.docx` file how many comments and tracked changes it holds.
- `docs.convert` writes the document as a new Markdown file or PDF in the project. It asks before it writes, and it never replaces a file.

A slide deck reads as one section per slide, with its speaker notes below it. A workbook reads as one table per sheet, with each cell's value rather than its formula. Pictures keep only their description.

### Tracked changes and comments

In a `.docx` file, tracked changes and comments show where they are, in [CriticMarkup](https://github.com/CriticMarkup/CriticMarkup-toolkit):

| Markup | Meaning |
|--------|---------|
| `{++text++}{>>inserted by Ana Lima, 2026-11-03<<}` | Text Ana inserted on that day |
| `{--text--}{>>deleted by Ana Lima<<}` | Text Ana deleted. The date shows when the file has it |
| `{--text--}{>>moved away by Ana Lima<<}` and `{++text++}{>>moved here by Ana Lima<<}` | Text Ana moved, at its old place and its new one |
| `{==text==}{>>Ana Lima: Check this figure<<}` | A comment on the marked text |
| `{>>Ben Ode (reply): Fixed<<}` | A reply, after the comment it answers |

Neighbouring changes of one kind by the same person on the same day show as one. Formatting changes are only counted by `docs.info`. Tracked changes in headers, footers and footnotes show as accepted, and a comment in one of them follows the document in a paragraph of its own. When Caudra cannot read the comments and tracked changes of a damaged file, it reads the document without them under a note that says so, and `docs.info` gives the reason.

### Converting to PDF

`docs.convert` with `to: "pdf"` typesets the Markdown with Typst on A4 pages. Headings, paragraphs, lists, tables, links, bold and italic carry over. Insertions show underlined in green, deletions struck through in red, and comments in grey brackets. The layout, fonts, colours, pictures, headers and footers of the original do not carry over. For a PDF that looks like the original, export it from Word, PowerPoint or Excel.

Caudra reads Office files in a separate process that gets 60 seconds and 2 GiB of memory, as it does PDFs. It refuses a file that needs a password. The agent cannot create or change Office files.

## In the web UI (experimental)

The [web UI](/docs/serve/) of the experimental `caudra serve` shows a live preview of Typst documents, and [compares two versions of a PDF](/docs/serve/#files-and-changes-experimental) page by page.

Open a `.typ` file, and its tab shows the compiled PDF beside the editor, or below it on a narrow screen. **Preview** in the tab bar shows or hides it. The preview compiles the file as it is on disk. It compiles again after you save, and after a change to another file the document reads, such as an included chapter or an image.

Errors and warnings are listed above the PDF, with their hints and the lines they were called from. Click one to open its file at that line and column, if the file is in the worktree. While the file has no unsaved edits, the editor also marks its problems. When the document has errors, the preview keeps the last PDF that compiled and says so.

The preview downloads no packages. For a package missing from the cache, it tells you to ask the agent to compile the document. The PDF goes only to your browser, and the preview writes no file.

To start a document from a template, open **New tab**, then **Typst document…** under **New file**, or **Document** on [Home](/docs/serve/#home). Pick the worktree and one of its templates, which include the user and project templates, then name the file. **Create** copies the template's files and opens the new document with its preview. It never replaces a file and never writes outside the worktree.

## Limits

| Limit | Value |
|-------|-------|
| One compile | 60 seconds and 2 GiB of memory, in a process of its own |
| Files a document reads | Only inside the project, or inside the main file's folder when that file is outside the project |
| One input file | 64 MiB |
| Pages shown by one `typst.preview` call | 8 |
| PNG or SVG pages written by one `typst.compile` call | 64 |
| Packages downloaded by one call | 16 |
| One package | 64 MiB to download, 256 MiB unpacked |
| One PDF in the web preview | 64 MiB |
| One PDF that `pdf` calls read | 256 MiB |
| Pages shown by one `pdf.render` call | 8 |
| Images written by one `pdf.images` call | 200 |
| Pages of each PDF in one `pdf.diff` call | 200 |
| Each PDF in a web UI diff | 64 MiB and 200 pages |
| One Office file that `docs` calls or `file_read` read | 256 MiB, 60 seconds and 2 GiB of memory |
| Text one `docs.read` call returns | 2 MiB |

## Typst version

Caudra compiles with Typst 0.15.1, and the skill teaches that version. Another Typst version comes only with another Caudra release. A package that needs a newer Typst fails to compile. Examples written for older versions of Typst can use names that 0.15 changed, and the errors name them, so the agent can fix them.
