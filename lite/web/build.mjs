import { fileURLToPath } from "node:url";
import { build } from "../../web-frontend/src/main/v3/node_modules/vite/dist/node/index.js";

const directory = fileURLToPath(new URL(".", import.meta.url));
const root = fileURLToPath(
  new URL("../../web-frontend/src/main/v3/apps/web/", import.meta.url),
);
process.chdir(root);
await build({ root, build: { outDir: directory + "dist", emptyOutDir: true } });
