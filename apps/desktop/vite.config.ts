import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import react from "@vitejs/plugin-react";
import { defineConfig, type Plugin } from "vite";

const compactMascotManifest: Plugin = {
  name: "compact-mascot-manifest",
  apply: "build",
  async writeBundle({ dir }) {
    if (!dir) return;
    const manifestPath = join(dir, "mascots/agent-halo-roster/manifest.json");
    const manifest: unknown = JSON.parse(await readFile(manifestPath, "utf8"));
    await writeFile(manifestPath, JSON.stringify(manifest));
  },
};

export default defineConfig({
  plugins: [react(), compactMascotManifest],
  clearScreen: false,
  server: {
    host: "127.0.0.1",
    port: 47622,
    strictPort: true,
  },
});
