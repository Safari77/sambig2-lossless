import { defineConfig } from 'wxt';

export default defineConfig({
  manifest: ({ browser }) => {
    const isFirefox = browser === 'firefox';

    return {
      name: 'sambig2 — Lossless JBIG2 PDF/A-2b',
      short_name: 'sambig2',
      description:
        'Convert web and local images into archival lossless JBIG2 PDF/A-2b documents locally in WebAssembly.',
      version: '0.1.0',
      icons: {
        16: 'icons/icon-16.png',
        32: 'icons/icon-32.png',
        48: 'icons/icon-48.png',
        128: 'icons/icon-128.png',
      },
      action: {
        default_title: 'Open sambig2 JBIG2 PDF Queue',
        default_icon: {
          16: 'icons/icon-16.png',
          32: 'icons/icon-32.png',
        },
      },
      content_security_policy: {
        extension_pages: "script-src 'self' 'wasm-unsafe-eval'",
      },
      permissions: [
        'contextMenus',
        'downloads',
        'storage',
        'scripting',
        'activeTab',
        ...(isFirefox ? [] : ['sidePanel', 'offscreen']),
      ],
      host_permissions: ['<all_urls>'],
      ...(isFirefox
        ? {
            sidebar_action: {
              default_panel: 'sidepanel.html',
              default_title: 'sambig2 JBIG2 PDF',
              default_icon: {
                16: 'icons/icon-16.png',
                32: 'icons/icon-32.png',
              },
              open_at_install: false,
            },
            browser_specific_settings: {
              gecko: {
                id: 'sambig2-lossless@safari77.github.io',
                strict_min_version: '140.0',
                data_collection_permissions: {
                  required: ['none'],
                },
              },
              gecko_android: {
                strict_min_version: '142.0',
              },
            },
          }
        : {
            side_panel: {
              default_path: 'sidepanel.html',
            },
          }),
    };
  },
  hooks: {
    'build:manifestGenerated': (wxt, manifest) => {
      const record = manifest as Record<string, unknown>;
      if (wxt.config.browser === 'firefox') {
        delete record.side_panel;
      } else {
        delete record.sidebar_action;
        delete record.browser_specific_settings;
      }
    },
  },
  vite: () => ({
    assetsInclude: ['**/*.wasm'],
    build: {
      assetsInlineLimit: 0,
    },
    worker: {
      format: 'es',
    },
  }),
});
