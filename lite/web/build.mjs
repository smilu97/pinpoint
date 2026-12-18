import { fileURLToPath } from "node:url";
import { build } from "../../web-frontend/src/main/v3/node_modules/vite/dist/node/index.js";

const directory = fileURLToPath(new URL(".", import.meta.url));
const root = fileURLToPath(
  new URL("../../web-frontend/src/main/v3/apps/web/", import.meta.url),
);
process.chdir(root);
await build({ root, build: { outDir: directory + "dist", emptyOutDir: true } });

// Keep chart labels, units and field ordering in sync with inspector-web.
const { readFileSync, writeFileSync } = await import('node:fs');
const yaml = (await import('../../web-frontend/src/main/v3/node_modules/js-yaml/index.js')).default;
const definitions = {};
for (const scope of ['agent', 'application']) {
  const file = directory + '../../inspector-module/inspector-web/src/main/resources/inspector/web/inspector-definition-for-' + scope + '.yml';
  const { mappings } = yaml.load(readFileSync(file, 'utf8'));
  definitions[scope] = Object.fromEntries(mappings.map(m => [m.definitionId, m]));
}
writeFileSync(directory + 'dist/inspector.json', JSON.stringify(definitions));
