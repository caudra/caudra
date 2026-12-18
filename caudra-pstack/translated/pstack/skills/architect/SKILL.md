---
name: architect
description: "Sketch types, signatures, and module structure before code, then stay in the loop while implementation fills in. Use for /pstack:architect, 'architect this', 'design this', or non-trivial work where jumping to code would lock in the wrong shape."
disable-model-invocation: true
---

# Architect

Before writing code, trace every system the change touches, then sketch two different shapes for it (types, signatures, module boundaries) and pick the one where each piece of state has one owner, each task has one way to do it, and callers need to know least. Redesign instead of patching if workarounds repeat.

For a large or contested design, run the **arena** skill instead of sketching alone.

Use the requested format. Mermaid fits a simple Markdown sketch. For an architecture map or domain model the team will rearrange, use `drawing` in `code` for editable Excalidraw. Label ownership and dependencies so readers can compare the designs. For a printable proposal, load `typst`.
