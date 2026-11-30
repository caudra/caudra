const text = await files.read("todo.txt");
const upper = text.split("\n").map((line) => line.toUpperCase()).join("\n");
const written = await files.write("TODO.txt", upper);
console.log(`wrote ${written.bytes} bytes`);
return written;
