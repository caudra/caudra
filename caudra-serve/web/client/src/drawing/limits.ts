import type { ImageType } from "./image-size"

/** Every bound a drawing keeps to open as a picture. `openDrawing` refuses a file past any of them,
 * and `testdata/drawing-limits.json` in the `drawing` module holds the inputs both sides test them
 * with. Of 729 cases from the reviews, the cost measurements, and the edge of each limit, the
 * slowest the gate admits took 1.44 s to open and draw at `pixels` in headless Chromium, and 1.31 s
 * in headless Firefox, as the median of three runs. */
export const DRAWING_LIMITS = {
  /** The largest file, the bound the `drawing` module and the workbench read and write drawings
   * within: twice what other files may hold, as a drawing keeps its images inside the file. */
  bytes: 16 * 1024 * 1024,
  /** The most levels lists and objects nest, the file's own object included: the `drawing`
   * module's JSON parser reads no deeper. */
  depth: 127,
  /** The most elements, as the `drawing` module bounds them. */
  elements: 20_000,
  /** The largest position, size, angle, font size, or point, in scene units either way. */
  coordinate: 100_000,
  /** The longest line or arrow, in scene units across or down: the pinned restore deletes a longer one. */
  linearSpan: 75_000,
  /** The widest stroke, which also sets the gap between fill lines. */
  strokeWidth: 100,
  roughness: 10,
  /** The most points one line, arrow, or freehand stroke holds. */
  points: 10_000,
  /** The longest text or link, in UTF-8 bytes, as the `drawing` module bounds texts. */
  textBytes: 64 * 1024,
  /** The least and most line height a text may have, set or worked out from its height, in font
   * sizes: around the 1.15 to 1.25 the pinned fonts use. */
  leastLineHeight: 0.5,
  lineHeight: 5,
  /** The most combining marks (Unicode Mn and Me) a drawn text, a frame's name, or an embed's link
   * may hold in a row once decomposed (NFD),
   * format characters (Cf) between them aside, since marks after one still stack. A picture frames
   * a text by its advance and line height, and a letter's stack of more marks inks past that frame
   * at a device pixel ratio of 0.5. */
  markStack: 4,
  /** The longest frame name, in UTF-16 units: the pinned version shortens a name to fit its frame in
   * time that grows with the square of its length, and one frame with a name this long is priced
   * within `work`. */
  frameName: 800,
  /** The longest fractional index, in UTF-16 units: restore makes keys between an element's
   * neighbours in time that grows with their length. The keys the pinned version makes after 1,750
   * moves into one gap are 294 long. */
  index: 300,
  /** The most elements bound to one element, or texts that name one container: restore looks each
   * text up in its container's list. */
  bindings: 1_000,
  /** The most pixels one embedded image decodes to. */
  imagePixels: 16_000_000,
  /** The most pixels a drawing's images decode to together. */
  drawingImagePixels: 32_000_000,
  /** The most a drawing may cost to draw, in microseconds as `DRAWING_COSTS` prices it. */
  work: 1_500_000,
  /** The most pixels a picture of a drawing holds, which the work estimate assumes. */
  pixels: 4_000_000,
  /** The longest side of a picture in pixels, within what every supported browser's canvas holds. */
  pictureSide: 16_384,
  /** The most a picture enlarges a drawing. */
  pictureScale: 2,
  /** How far the scale the export asks for may pass the one the estimate priced, for rounding. */
  scaleSlack: 1.01,
} as const

/** What drawing costs the pinned Excalidraw in microseconds, measured in headless Chromium and
 * Firefox at `DRAWING_LIMITS.pixels`, each from the slower engine and rounded up. Scene units are
 * the drawing's own; pixels are the picture's, at the scale it draws at. */
export const DRAWING_COSTS = {
  /** Restoring and exporting any drawing: a canvas, fonts, and the PNG. */
  picture: 100_000,
  /** One element of each type in its costliest everyday form: rounded, filled, rotated, linked, in a frame. */
  element: {
    rectangle: 220,
    diamond: 245,
    ellipse: 130,
    text: 70,
    arrow: 140,
    line: 90,
    draw: 90,
    freedraw: 170,
    frame: 70,
    magicframe: 80,
    image: 100,
    embeddable: 300,
    iframe: 300,
    stickynote: 150,
  } as Readonly<Record<string, number>>,
  /** One point of a line or arrow, drawn as two rough curves. */
  linearPoint: 25,
  /** One point rough.js samples on an ellipse's outline whose stroke, as wide as the pin draws it,
   * may be a pixel wide or more at the picture's scale, which the stroker widens. */
  ellipsePoint: 2,
  /** One point of a solid fill on an ellipse, which rough.js samples again for the fill whatever the
   * stroke. */
  ellipseFillPoint: 0.5,
  /** One point of a freehand stroke, which restore copies and perfect-freehand moves. */
  freedrawPoint: 0.6,
  /** One point of a line or arrow times one pixel of its length: a row of pixels that many of one
   * path's segments cross draws in time that grows with how many do, and slower when a curve through
   * the points swings past each sharp turn and crosses it again and again. */
  linearCrossing: 0.0039,
  /** One point of a line or arrow times one pixel of its stroke's width: rough.js draws each segment
   * of a sharp path as a path of its own, twice, each with round caps as wide as the stroke, and each
   * spans as many rows of pixels as the stroke is wide, however short the segment. */
  strokePoint: 20,
  /** One point of the outline the renderer fills for a freehand stroke, as `freedrawOutline` bounds
   * them: a corner of perfect-freehand's adds 28. */
  outlinePoint: 2.6,
  /** The square of an outline's points, and its points times the pixels of its outline: the rows of
   * pixels the outline's edges cross hold more edges the more it has, even when it is too small to see.
   * The square is priced for a stroke whose corners all stand in one place, such as a comb whose teeth
   * retrace one line, which the laser pointer outlines slowest. */
  outlineSquared: 0.00025,
  outlineCrossing: 0.000003,
  /** One segment the laser pointer measures as it adds a point of a stroke of constant width. */
  tailMeasure: 0.017,
  /** One distance the Douglas-Peucker `simplify` measures, background or not: on the points of a
   * freehand stroke whose ends meet, before the renderer's fill curve, and on the points rough.js's
   * `path` samples on an elbow arrow or a rounded shape. */
  simplifyTest: 0.05,
  /** One point of a freehand stroke or line whose ends meet times one pixel of its length, for the
   * solid fill the renderer draws through its points: a row of pixels that many of the fill's
   * segments cross fills in time that grows with how many do. */
  fillCrossing: 0.0005,
  /** One point of a rough path times one pixel of the most rough.js moves it on each axis, per
   * pass: it moves every point of a line's or arrow's two strokes, and of its solid fill, however
   * close the points are, so a path through points a fraction of a pixel apart swings out and back
   * at each one. */
  roughOffset: 3,
  /** Routing an elbow arrow, which restore does again when its points are not at right angles. */
  elbowRoute: 120,
  /** An element a picture does not draw: a deleted one, one too small to see, or an empty text. The
   * picture's restore or an editor's still reads it. */
  undrawn: 16,
  /** One point of a path a picture does not draw, which restore copies. */
  restorePoint: 0.27,
  /** Each element times each character of the longest fractional index: restore makes a key for an
   * element between neighbours as long as theirs. */
  indexCharacter: 0.16,
  /** One character of text, of a frame's name, or of the label an embed's box draws. */
  character: 1,
  /** One line of text, which the pinned version draws with a call of its own. */
  textLine: 3,
  /** One pixel of a character's glyph, a square of its font size at the picture's scale. */
  glyphPixel: 0.0027,
  /** The first text a font, a family at a size, draws. */
  newFont: 270,
  /** The first draw of a code point in a font, by the font's size in pixels at the picture's scale: a
   * least, then a cost per pixel, up to a most. One the fonts the web UI serves for the family hold,
   * and one they do not, which the browser looks for in the system's fonts. */
  servedGlyph: { least: 13, pixel: 1.2, most: 300 },
  unservedGlyph: { least: 110, pixel: 3.3, most: 240 },
  /** Each draw of a code point, by the font's size in pixels as above, which costs the most when the
   * engine no longer keeps the glyph. One the served fonts hold, and one they do not. */
  servedCharacter: { least: 4, pixel: 0.25, most: 30 },
  unservedCharacter: { least: 22, pixel: 0.65, most: 30 },
  /** Rewriting one arrow binding of the schema 0.18.1 and older write. */
  bindingRepair: 30,
  /** One point of the element such a binding names, which the rewrite tests one by one. */
  bindingPoint: 6,
  /** The square of a frame name's length, which the pinned version measures prefix by prefix. */
  frameNameSquared: 1.8,
  /** One scene unit a fill pattern scans across, per pass: the pinned rough.js steps one unit at a time. */
  fillScan: 0.21,
  /** One fill line, per pass. */
  fillLine: 1.5,
  /** One dash or dot of a dashed or dotted outline. */
  dash: 0.42,
  /** One pixel of an outline's or fill line's length. */
  strokePixel: 0.05,
  /** One pixel of a freehand stroke's outline, along either side. */
  freedrawPixel: 0.037,
  /** One pixel a fill or stroke covers. */
  coverPixel: 0.0005,
  /** One pixel of a sticky note, whatever its background: the pinned version fills its shadow and
   * the note, then strokes its edge clipped to the note, each priced over the whole note. */
  stickyNotePixel: 0.005,
  /** Each embedded image file a picture draws, each byte of it, and each pixel it decodes to, by its type. */
  image: {
    "image/png": { file: 810, byte: 0.15, pixel: 0.011 },
    "image/jpeg": { file: 430, byte: 0.09, pixel: 0.016 },
    "image/gif": { file: 460, byte: 0.06, pixel: 0.027 },
    "image/webp": { file: 540, byte: 0.17, pixel: 0.023 },
  } as Readonly<Record<ImageType, { file: number; byte: number; pixel: number }>>,
  /** One pixel of a PNG that stores its rows in Adam7 passes, in place of its type's price. */
  interlacedPixel: 0.1,
  /** One byte the PNG streams a picture checks inflate to. */
  inflatedByte: 0.0036,
  /** One scan of a JPEG, and one scan times one pixel. */
  scan: 0.19,
  scanPixel: 0.0017,
  /** One frame of an animation. */
  frame: 1.3,
  /** The square of an animated WebP's frames. */
  webpFrameSquared: 0.0056,
  /** One pixel of the picture that images cover, up to the picture's pixels: the PNG holds an image's
   * detail, which costs the most to encode. */
  imageCoverPixel: 0.11,
  /** One byte of the file outside its whitespace and its images' data URLs, which the browser parses.
   * Millions of empty objects cost the most a byte. */
  fileByte: 0.11,
  /** One byte of whitespace outside strings, such as the indentation an editor saves. */
  whitespaceByte: 0.022,
} as const
