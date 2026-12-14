import { defineConfig } from "vite";

export default defineConfig({
  build: {
    lib: {
      entry: {
        index: "src/index.ts",
        catalog: "src/catalog.ts",
        "styles/moods": "src/styles/moods.ts",
        "styles/pixelbot": "src/styles/pixelbot.ts",
        "styles/sprouts": "src/styles/sprouts.ts",
      },
      formats: ["es"],
    },
    rolldownOptions: { external: [/^react(\/.*)?$/, "zod", "svg-pathdata", "@rgrove/parse-xml"] },
  },
});
