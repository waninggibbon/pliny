// Bundles the page into dist/, which Tauri then embeds in the app.
import { cp, mkdir, rm } from "node:fs/promises";
import { build } from "esbuild";

await rm("dist", { recursive: true, force: true });
await mkdir("dist");
await build({
  entryPoints: ["src/main.ts"],
  outdir: "dist",
  bundle: true,
  format: "esm",
  // Keeps the self-test in a file of its own that a normal launch never loads.
  splitting: true,
  minify: true,
  target: "safari17",
  logLevel: "warning",
});
await cp("src/index.html", "dist/index.html");
await cp("src/style.css", "dist/style.css");
