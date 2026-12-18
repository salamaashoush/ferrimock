#!/usr/bin/env node
/**
 * Mirror repo-root CHANGELOG.md and UPGRADING.md into site/docs if present.
 * Rewrites repo-relative links (./README.md, ./docs/, ./crates/) to absolute
 * GitHub URLs so the Rspress build does not flag them as dead links.
 */

import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const siteRoot = resolve(__dirname, '..');
const repoRoot = resolve(siteRoot, '..');

const GH = 'https://github.com/salamaashoush/ferrimock/blob/main';

/** Rewrite known relative links to site routes or absolute GitHub URLs. */
function rewriteRepoLinks(md) {
  return md
    .replace(
      /\]\((?:\.\/)?CHANGELOG\.md(#[^)]*)?\)/g,
      (_, hash = '') => `](/changelog${hash})`,
    )
    .replace(
      /\]\((?:\.\/)?UPGRADING\.md(#[^)]*)?\)/g,
      (_, hash = '') => `](/upgrading${hash})`,
    )
    .replace(/\]\(\.\/([^)]+)\)/g, (_, p) => `](${GH}/${p})`)
    .replace(/\]\((docs\/[^)]+)\)/g, (_, p) => `](${GH}/${p})`);
}

const files = [
  { src: 'CHANGELOG.md', dest: 'docs/changelog.md' },
  { src: 'UPGRADING.md', dest: 'docs/upgrading.md' },
];

for (const { src, dest } of files) {
  const srcPath = resolve(repoRoot, src);
  if (!existsSync(srcPath)) {
    continue;
  }
  const raw = readFileSync(srcPath, 'utf8');
  const rewritten = rewriteRepoLinks(raw);
  writeFileSync(resolve(siteRoot, dest), rewritten);
  console.log(`synced ${src} → ${dest}`);
}
