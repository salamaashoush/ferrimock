import * as path from 'node:path';
import { defineConfig, type RspressPlugin } from '@rspress/core';
import { RemarkCodeBlockToGlobalComponentPluginFactory } from 'rspress-plugin-devkit';
import { remarkLive } from './theme/live/remarkLive.mjs';

function ferrimockMermaidPlugin(): RspressPlugin {
  const remarkMermaid = new RemarkCodeBlockToGlobalComponentPluginFactory({
    components: [
      {
        lang: 'mermaid',
        componentPath: path.join(
          __dirname,
          'theme/components/FerrimockMermaid.tsx',
        ),
        childrenProvider: () => [],
        propsProvider: (code: string) => ({ code }),
      },
    ],
  });
  return {
    name: 'ferrimock-mermaid',
    markdown: {
      remarkPlugins: [remarkMermaid.remarkPlugin],
      globalComponents: remarkMermaid.mdxComponents,
    },
    builderConfig: remarkMermaid.builderConfig,
  };
}

/** Code blocks marked `live`, which a reader can change and run. */
function ferrimockLivePlugin(): RspressPlugin {
  const component = (name: string) =>
    path.join(__dirname, `theme/components/${name}.tsx`);
  return {
    name: 'ferrimock-live',
    markdown: {
      remarkPlugins: [remarkLive],
      globalComponents: [component('Live'), component('FileMaker')],
    },
  };
}

const SITE_URL = 'https://salamaashoush.github.io/ferrimock';
const OG_IMAGE = `${SITE_URL}/og.png`;
const SITE_TITLE = 'ferrimock: mock any API from one file, then check it';
const SITE_DESCRIPTION =
  'Mock HTTP, GraphQL, WebSocket, MCP and LLM APIs from YAML, TypeScript or Rust. Prove the rules you wrote down, and test the real server against the same file.';

export default defineConfig({
  root: path.join(__dirname, 'docs'),
  base: '/ferrimock/',
  title: 'ferrimock',
  description: SITE_DESCRIPTION,
  lang: 'en',
  icon: '/favicon.svg',
  logo: {
    light: '/logo-light.svg',
    dark: '/logo-dark.svg',
  },
  logoText: '',
  llms: true,
  plugins: [ferrimockMermaidPlugin(), ferrimockLivePlugin()],
  globalStyles: path.join(__dirname, 'docs', 'styles', 'index.css'),
  head: [
    ['link', { rel: 'preconnect', href: 'https://fonts.googleapis.com' }],
    [
      'link',
      {
        rel: 'preconnect',
        href: 'https://fonts.gstatic.com',
        crossorigin: 'anonymous',
      },
    ],
    [
      'link',
      {
        rel: 'stylesheet',
        href: 'https://fonts.googleapis.com/css2?family=IBM+Plex+Sans:wght@400;500;600;700&family=JetBrains+Mono:wght@400;500;600;700&family=Outfit:wght@600;700;800&display=swap',
      },
    ],
    ['meta', { name: 'theme-color', content: '#10b981' }],
    ['meta', { name: 'twitter:card', content: 'summary_large_image' }],
    ['meta', { name: 'twitter:image', content: OG_IMAGE }],
    ['meta', { name: 'twitter:title', content: SITE_TITLE }],
    ['meta', { name: 'twitter:description', content: SITE_DESCRIPTION }],
    ['meta', { property: 'og:type', content: 'website' }],
    ['meta', { property: 'og:site_name', content: 'ferrimock' }],
    ['meta', { property: 'og:title', content: SITE_TITLE }],
    ['meta', { property: 'og:description', content: SITE_DESCRIPTION }],
    ['meta', { property: 'og:image', content: OG_IMAGE }],
    ['meta', { property: 'og:image:width', content: '1200' }],
    ['meta', { property: 'og:image:height', content: '630' }],
    ['meta', { property: 'og:url', content: SITE_URL }],
    [
      'link',
      { rel: 'icon', type: 'image/svg+xml', href: '/ferrimock/favicon.svg' },
    ],
    [
      'link',
      { rel: 'mask-icon', href: '/ferrimock/icon.svg', color: '#10b981' },
    ],
  ],
  themeConfig: {
    enableContentAnimation: true,
    enableScrollToTop: true,
    hideNavbar: 'auto',
    llmsUI: {
      placement: 'title',
      viewOptions: ['markdownLink', 'chatgpt', 'claude'],
    },
    footer: {
      message:
        'Released under MIT OR Apache-2.0. © 2025–2026 ferrimock contributors.',
    },
    socialLinks: [
      {
        icon: 'github',
        mode: 'link',
        content: 'https://github.com/salamaashoush/ferrimock',
      },
      {
        icon: 'npm',
        mode: 'link',
        content: 'https://www.npmjs.com/package/ferrimock',
      },
    ],
    editLink: {
      docRepoBaseUrl:
        'https://github.com/salamaashoush/ferrimock/edit/main/site/docs',
    },
    lastUpdated: true,
  },
  builderConfig: {
    html: {
      tags: [
        {
          tag: 'meta',
          attrs: { name: 'author', content: 'Salama Ashoush' },
        },
      ],
    },
  },
});
