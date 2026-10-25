// Bundles the web UI into dist/ for Tauri. `node build.mjs --watch` rebuilds on change.
import * as esbuild from 'esbuild';
import { cpSync, mkdirSync } from 'node:fs';

const watch = process.argv.includes('--watch');
mkdirSync('dist', { recursive: true });
cpSync('index.html', 'dist/index.html');
cpSync('src-tauri/icons/128x128@2x.png', 'dist/icon.png');

const ctx = await esbuild.context({
  entryPoints: { app: 'src/main.js' },
  outdir: 'dist',
  bundle: true,
  format: 'esm',
  target: 'chrome120',
  minify: !watch,
  sourcemap: watch,
  logLevel: 'info',
});
if (watch) {
  await ctx.watch();
} else {
  await ctx.rebuild();
  await ctx.dispose();
}
