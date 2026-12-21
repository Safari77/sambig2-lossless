import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { defineConfig } from 'wxt';

const CHROME_ICON_SIZES = [16, 32, 48, 128] as const;
// User stylesheets in librsvg require `!important` to override author `<style>` rules.
const CHROME_ICON_HALO_CSS =
  '.outer-halo { stroke: #ffffff !important; stroke-opacity: 0.35 !important; }\n';

const PACKAGE_VERSION: string = (() => {
  const pkgPath = new URL('./package.json', import.meta.url);
  const pkg = JSON.parse(fs.readFileSync(pkgPath, 'utf8')) as { version?: unknown };
  if (typeof pkg.version !== 'string' || pkg.version.length === 0) {
    throw new Error('extension/package.json must define a non-empty string "version"');
  }
  return pkg.version;
})();

export default defineConfig({
  manifest: ({ browser }) => {
    const isFirefox = browser === 'firefox';

    return {
      name: 'sambig2 — Lossless JBIG2 PDF/A-2b',
      short_name: 'sambig2',
      description:
        'Convert web and local images into archival lossless JBIG2 PDF/A-2b documents locally in WebAssembly.',
      version: PACKAGE_VERSION,
      icons: isFirefox
        ? {
            16: 'icons/icon.svg',
            32: 'icons/icon.svg',
            48: 'icons/icon.svg',
            128: 'icons/icon.svg',
          }
        : {
            16: 'icons/icon-16.png',
            32: 'icons/icon-32.png',
            48: 'icons/icon-48.png',
            128: 'icons/icon-128.png',
          },
      action: {
        default_title: 'Open sambig2 JBIG2 PDF Queue',
        default_icon: isFirefox
          ? {
              16: 'icons/icon.svg',
              32: 'icons/icon.svg',
            }
          : {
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
                16: 'icons/icon.svg',
                32: 'icons/icon.svg',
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
    'build:before': () => {
      const wasmPkgPath = new URL('./src/wasm/package.json', import.meta.url);
      const wasmPkg = JSON.parse(fs.readFileSync(wasmPkgPath, 'utf8')) as { version?: unknown };
      if (wasmPkg.version !== PACKAGE_VERSION) {
        throw new Error(
          `Stale Wasm package in extension/src/wasm (version ${String(wasmPkg.version)}, expected ${PACKAGE_VERSION}). Run \`wasm-pack build crates/sambig2-pdf-wasm --target web --profile wasm-release --no-opt --no-gitignore --out-dir ../../extension/src/wasm\` first.`,
        );
      }
    },
    'build:publicAssets': (wxt, files) => {
      if (wxt.config.browser === 'firefox') {
        return;
      }

      const svgPath = path.join(wxt.config.publicDir, 'icons', 'icon.svg');
      const outDir = path.join(wxt.config.wxtDir, 'chrome-icons');
      const cssPath = path.join(outDir, 'halo.css');
      fs.mkdirSync(outDir, { recursive: true });
      fs.writeFileSync(cssPath, CHROME_ICON_HALO_CSS, 'utf8');

      for (const size of CHROME_ICON_SIZES) {
        const pngPath = path.join(outDir, `icon-${size}.png`);
        try {
          execFileSync(
            'rsvg-convert',
            ['-w', String(size), '-h', String(size), '-s', cssPath, '-o', pngPath, svgPath],
            { stdio: 'pipe' },
          );
        } catch (err) {
          const code =
            typeof err === 'object' && err !== null && 'code' in err
              ? String((err as { code?: unknown }).code)
              : '';
          if (code === 'ENOENT') {
            throw new Error(
              'Chrome MV3 builds require `rsvg-convert` (librsvg) on PATH to rasterize public/icons/icon.svg into PNG manifest icons.',
            );
          }
          throw err;
        }
        files.push({
          absoluteSrc: pngPath,
          relativeDest: `icons/icon-${size}.png`,
        });
      }
    },
    'build:manifestGenerated': (wxt, manifest) => {
      const record = manifest as Record<string, unknown>;
      if (wxt.config.browser === 'firefox') {
        delete record.side_panel;
        const sidebarAction =
          typeof record.sidebar_action === 'object' && record.sidebar_action !== null
            ? (record.sidebar_action as Record<string, unknown>)
            : {};
        // WXT regenerates `sidebar_action` from the `sidepanel` entrypoint after merging
        // `manifest`, so re-apply Firefox icon/title/open_at_install fields here.
        record.sidebar_action = {
          ...sidebarAction,
          default_panel: 'sidepanel.html',
          default_title: 'sambig2 JBIG2 PDF',
          default_icon: {
            16: 'icons/icon.svg',
            32: 'icons/icon.svg',
          },
          open_at_install: false,
        };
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
