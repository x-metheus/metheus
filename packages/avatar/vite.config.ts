import { defineConfig } from "vite";

export default defineConfig({
  build: {
    lib: {
      entry: {
        index: "src/index.ts",
        catalog: "src/catalog.ts",
        "styles/cats": "src/styles/cats.ts",
        "styles/clay": "src/styles/clay.ts",
        "styles/critters": "src/styles/critters.ts",
        "styles/dogs": "src/styles/dogs.ts",
        "styles/gaze": "src/styles/gaze.ts",
        "styles/gaze-3d": "src/styles/gaze-3d.ts",
        "styles/initial-face": "src/styles/initial-face.ts",
        "styles/moods": "src/styles/moods.ts",
        "styles/pixelbot": "src/styles/pixelbot.ts",
        "styles/sprouts": "src/styles/sprouts.ts",
        "styles/thumbs": "src/styles/thumbs.ts",
        "styles/voxel-art": "src/styles/voxel-art.ts",
        "styles/voxel-bot": "src/styles/voxel-bot.ts",
      },
      formats: ["es"],
    },
    rolldownOptions: { external: [/^react(\/.*)?$/, "zod", "svg-pathdata", "@rgrove/parse-xml"] },
  },
});
