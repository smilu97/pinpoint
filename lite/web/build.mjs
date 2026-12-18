import { fileURLToPath } from "node:url";
import { build } from "../../web-frontend/src/main/v3/node_modules/vite/dist/node/index.js";

const directory = fileURLToPath(new URL(".", import.meta.url));
const root = fileURLToPath(
  new URL("../../web-frontend/src/main/v3/apps/web/", import.meta.url),
);
process.chdir(root);
await build({
  root,
  configFile: false,
  define: { "process.env": {}, global: {} },
  plugins: [
    (
      await import("../../web-frontend/src/main/v3/node_modules/vite-plugin-svgr/dist/index.js")
    ).default(),
  ],
  resolve: { dedupe: ["react", "react-dom"] },
  build: {
    outDir: directory + "dist",
    emptyOutDir: true,
    assetsInlineLimit: Infinity,
    cssCodeSplit: false,
    rollupOptions: {
      input: directory + "main.jsx",
      output: {
        entryFileNames: "lite.js",
        assetFileNames: "lite.[ext]",
        manualChunks: undefined,
        inlineDynamicImports: true,
      },
    },
  },
});
