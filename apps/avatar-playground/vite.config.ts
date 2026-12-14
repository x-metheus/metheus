import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: { tsconfigPaths: true, dedupe: ["react", "react-dom", "@metheus/avatar", "cn"] },
  server: { fs: { allow: [".", "../metheus/src/components"] } },
});
