# Show a chart in another format

`chart.mmd` is the checked source. Show it in a ```` ```mermaid ```` block unless the operator asks for something else, and use the format the operator names when they name one.

## An editable drawing

When the operator asks for a drawing to edit or present, draw the reviewed states as an Excalidraw drawing with the `drawing` module of the `code` tool. Read `help("drawing")` first. Draw one box per chart state and one arrow per chart arrow, with the labels from `chart.mmd`. Keep the marks: a red border for `breaks`, an orange border for `mayBreak`, a blue border for each state on a bug path, and a dashed purple border for `repeats`, with a legend that names the rules as the chart's legend does.

The drawing is a copy. When the spec or the view changes, run the command again and redraw from the new `chart.mmd`. Never edit the drawing and report it as checked.

## Slides and reports

For a presentation, load the `slide-decks` skill and put the drawing or the Mermaid chart on a slide, with one slide per bug path from `report.md`. For a polished written report or a PDF, load the `typst` skill and build it from `report.md` and the chart.
