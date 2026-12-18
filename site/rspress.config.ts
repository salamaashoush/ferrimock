import * as path from 'node:path';
import { defineConfig, type RspressPlugin } from '@rspress/core';
import { RemarkCodeBlockToGlobalComponentPluginFactory } from 'rspress-plugin-devkit';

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

const SITE_URL = 'https://salamaashoush.github.io/ferrimock';
const OG_IMAGE = `${SITE_URL}/og.svg`;
const SITE_DESCRIPTION =
  'Rust-native declarative API mocking and pure-Rust formal verification across HTTP, OpenAPI, GraphQL, MCP 2025-11-25, and AI/LLM SSE streams — 102 ns wait-free routing, timed state machines, MSW drop-in SDK, and zero-Z3 model checking.';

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
  plugins: [ferrimockMermaidPlugin()],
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
        href: 'https://fonts.googleapis.com/css2?family=Inter:wght@400;500;600;700&family=JetBrains+Mono:wght@400;500;600;700&family=Space+Grotesk:wght@600;700&display=swap',
      },
    ],
    ['meta', { name: 'theme-color', content: '#c97b4a' }],
    ['meta', { name: 'twitter:card', content: 'summary_large_image' }],
    ['meta', { name: 'twitter:image', content: OG_IMAGE }],
    [
      'meta',
      {
        name: 'twitter:title',
        content:
          'ferrimock — Declarative mocking & formal verification, forged in Rust',
      },
    ],
    ['meta', { name: 'twitter:description', content: SITE_DESCRIPTION }],
    ['meta', { property: 'og:type', content: 'website' }],
    ['meta', { property: 'og:site_name', content: 'ferrimock' }],
    [
      'meta',
      {
        property: 'og:title',
        content:
          'ferrimock — Declarative mocking & formal verification, forged in Rust',
      },
    ],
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
      { rel: 'mask-icon', href: '/ferrimock/icon.svg', color: '#dea584' },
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
