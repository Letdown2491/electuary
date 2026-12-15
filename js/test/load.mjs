// Loads the library once for every test file.
import { readFile } from "node:fs/promises";
import init from "../pkg/electuary.js";

/** The WebAssembly instance's exports, for tests that look for leaks. */
export const wasm = await init({
  module_or_path: await readFile(new URL("../pkg/electuary_bg.wasm", import.meta.url)),
});

export * from "../pkg/electuary.js";

export const PHRASE_A =
  "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon " +
  "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon " +
  "abandon art";
export const PHRASE_B =
  "legal winner thank year wave sausage worth useful legal winner thank year wave sausage " +
  "worth useful legal winner thank year wave sausage worth title";

export const bytes = (text) => new TextEncoder().encode(text);
export const text = (b) => new TextDecoder().decode(b);
