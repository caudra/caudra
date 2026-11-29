/** JSON with arrays of numbers kept on one line, so a regenerated file diffs by row. */
export const formatJson = (value: unknown) =>
  JSON.stringify(value, null, 2).replace(/\[[-\d.e+,\s]+\]/g, array => array.replace(/\s+/g, "").replace(/,/g, ", ")) + "\n"
