import { browser } from 'wxt/browser';
import {
  clearQueue,
  countQueue,
  deleteTransientJob,
  enqueueItems,
  listQueue,
  putTransientJob,
} from '../lib/db';
import { encodeBlobsToPdf, encodeBlobsToWebp } from '../lib/encode-client';
import { dataUrlToBlob, fetchImageBlob } from '../lib/fetch-image';
import {
  buildMultiPdfFilename,
  buildSinglePdfFilename,
  buildWebpFilename,
} from '../lib/filename';
import { loadSettings } from '../lib/settings';
import type {
  BackgroundRuntimeMessage,
  EncoderSettings,
  OffscreenEncodeRequest,
  OffscreenEncodeResponse,
  OffscreenEncodeWebpRequest,
  OffscreenEncodeWebpResponse,
  OffscreenRevokeRequest,
  PickedImagePayload,
  TransientJobItem,
} from '../lib/types';

const MENU_PARENT_ID = 'sambig2-parent';
const MENU_SAVE_NOW_ID = 'sambig2-save-now';
const MENU_SAVE_WEBP_NOW_ID = 'sambig2-save-webp-now';
const MENU_ADD_QUEUE_ID = 'sambig2-add-queue';
const MENU_BUILD_QUEUE_ID = 'sambig2-build-queue';
const MENU_PICK_IMAGES_ID = 'sambig2-pick-images';

const BADGE_BG_COLOR = '#183a78';
const BADGE_ERR_COLOR = '#b91c1c';
const DOWNLOAD_SETTLE_TIMEOUT_MS = 60_000;

interface ChromeOffscreenApi {
  createDocument(params: {
    url: string;
    reasons: string[];
    justification: string;
  }): Promise<void>;
  closeDocument(): Promise<void>;
}

interface ChromeSidePanelApi {
  setPanelBehavior(options: { openPanelOnActionClick: boolean }): Promise<void>;
}

interface FirefoxSidebarActionApi {
  toggle?(): Promise<void> | void;
}

function getChromeOffscreen(): ChromeOffscreenApi | null {
  const g = globalThis as unknown as { chrome?: { offscreen?: ChromeOffscreenApi } };
  return typeof g.chrome?.offscreen?.createDocument === 'function' ? g.chrome.offscreen : null;
}

function getChromeSidePanel(): ChromeSidePanelApi | null {
  const g = globalThis as unknown as { chrome?: { sidePanel?: ChromeSidePanelApi } };
  return typeof g.chrome?.sidePanel?.setPanelBehavior === 'function' ? g.chrome.sidePanel : null;
}

function getFirefoxSidebarAction(): FirefoxSidebarActionApi | null {
  const b = browser as unknown as { sidebarAction?: FirefoxSidebarActionApi };
  return typeof b.sidebarAction?.toggle === 'function' ? b.sidebarAction : null;
}

let menuChain: Promise<void> = Promise.resolve();
let offscreenCreateInFlight: Promise<void> | null = null;
let activeOffscreenJobs = 0;

function enqueueMenuWork(task: () => Promise<void>): Promise<void> {
  menuChain = menuChain.then(task, task).catch((err) => {
    console.warn('[sambig2] context menu operation failed:', err);
  });
  return menuChain;
}

function formatBuildMenuTitle(count: number): string {
  const noun = count === 1 ? 'page' : 'pages';
  return `Build queued PDF (${count} ${noun})`;
}

async function setupContextMenus(): Promise<void> {
  const count = await countQueue();
  await browser.contextMenus.removeAll();

  browser.contextMenus.create({
    id: MENU_PARENT_ID,
    title: 'sambig2 JBIG2 PDF',
    contexts: ['image'],
  });

  browser.contextMenus.create({
    id: MENU_SAVE_NOW_ID,
    parentId: MENU_PARENT_ID,
    title: 'Save image as JBIG2 PDF',
    contexts: ['image'],
  });

  browser.contextMenus.create({
    id: MENU_SAVE_WEBP_NOW_ID,
    parentId: MENU_PARENT_ID,
    title: 'Save image as Lossless WebP',
    contexts: ['image'],
  });

  browser.contextMenus.create({
    id: MENU_ADD_QUEUE_ID,
    parentId: MENU_PARENT_ID,
    title: 'Add image to JBIG2 PDF queue',
    contexts: ['image'],
  });

  browser.contextMenus.create({
    id: MENU_BUILD_QUEUE_ID,
    parentId: MENU_PARENT_ID,
    title: formatBuildMenuTitle(count),
    contexts: ['image'],
    enabled: count > 0,
  });

  browser.contextMenus.create({
    id: MENU_PICK_IMAGES_ID,
    title: 'Pick multiple images on this page...',
    contexts: ['page', 'image'],
  });
}

async function syncQueueUiState(): Promise<number> {
  const count = await countQueue();
  const badgeText = count > 0 ? String(count) : '';

  await Promise.allSettled([
    browser.action.setBadgeBackgroundColor({ color: BADGE_BG_COLOR }),
    browser.action.setBadgeText({ text: badgeText }),
  ]);

  await enqueueMenuWork(async () => {
    try {
      await browser.contextMenus.update(MENU_BUILD_QUEUE_ID, {
        title: formatBuildMenuTitle(count),
        enabled: count > 0,
      });
    } catch {
      await setupContextMenus();
    }
  });

  try {
    await browser.runtime.sendMessage({
      type: 'QUEUE_UPDATED',
      count,
    } satisfies BackgroundRuntimeMessage);
  } catch {
    // No open Side Panel / Tab UI listening.
  }

  return count;
}

async function flashErrorBadge(reason: string): Promise<void> {
  console.error('[sambig2]', reason);
  await Promise.allSettled([
    browser.action.setBadgeBackgroundColor({ color: BADGE_ERR_COLOR }),
    browser.action.setBadgeText({ text: 'ERR' }),
  ]);
  setTimeout(() => {
    void syncQueueUiState();
  }, 4000);
}

async function ensureOffscreenDocument(offscreen: ChromeOffscreenApi): Promise<void> {
  const runtimeAny = browser.runtime as unknown as {
    getContexts?: (filter: { contextTypes: string[] }) => Promise<unknown[]>;
  };

  if (typeof runtimeAny.getContexts === 'function') {
    const existing = await runtimeAny.getContexts({
      contextTypes: ['OFFSCREEN_DOCUMENT'],
    });
    if (existing.length > 0) {
      return;
    }
  }

  if (offscreenCreateInFlight !== null) {
    await offscreenCreateInFlight;
    return;
  }

  offscreenCreateInFlight = offscreen
    .createDocument({
      url: 'offscreen.html',
      reasons: ['WORKERS', 'BLOBS'],
      justification:
        'Decode image Blobs and run JBIG2 PDF/A-2b WebAssembly encoding inside a Dedicated Web Worker.',
    })
    .finally(() => {
      offscreenCreateInFlight = null;
    });

  await offscreenCreateInFlight;
}

function waitForDownloadSettlement(downloadId: number): Promise<void> {
  return new Promise((resolve) => {
    let done = false;
    const finish = () => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      browser.downloads.onChanged.removeListener(onChanged);
      resolve();
    };

    const onChanged = (delta: { id: number; state?: { current?: string } }) => {
      if (delta.id !== downloadId) return;
      const state = delta.state?.current;
      if (state === 'complete' || state === 'interrupted') {
        finish();
      }
    };

    const timer = setTimeout(finish, DOWNLOAD_SETTLE_TIMEOUT_MS);
    browser.downloads.onChanged.addListener(onChanged);
  });
}

async function runHeadlessEncodeAndDownload(params: {
  source: 'queue' | 'transient';
  items?: TransientJobItem[];
  filename: string;
  settings: EncoderSettings;
  clearQueueOnSuccess: boolean;
}): Promise<void> {
  const jobId = crypto.randomUUID();
  const offscreen = getChromeOffscreen();

  if (params.source === 'transient' && params.items) {
    await putTransientJob(jobId, params.items);
  }

  try {
    if (offscreen) {
      activeOffscreenJobs += 1;
      let blobUrlToRevoke: string | null = null;
      try {
        await ensureOffscreenDocument(offscreen);
        const req: OffscreenEncodeRequest = {
          target: 'offscreen',
          type: 'OFFSCREEN_ENCODE_JOB',
          source: params.source,
          jobId,
          settings: params.settings,
        };
        const response = (await browser.runtime.sendMessage(req)) as
          | OffscreenEncodeResponse
          | undefined;

        if (!response || !response.ok) {
          throw new Error(response?.message || 'Offscreen encoding failed without a response.');
        }

        blobUrlToRevoke = response.blobUrl;
        const downloadId = await browser.downloads.download({
          url: response.blobUrl,
          filename: params.filename,
          saveAs: false,
        });

        await waitForDownloadSettlement(downloadId);
      } finally {
        if (blobUrlToRevoke) {
          const revokeReq: OffscreenRevokeRequest = {
            target: 'offscreen',
            type: 'OFFSCREEN_REVOKE_URL',
            blobUrl: blobUrlToRevoke,
          };
          await browser.runtime.sendMessage(revokeReq).catch(() => undefined);
        }
        activeOffscreenJobs = Math.max(0, activeOffscreenJobs - 1);
        if (activeOffscreenJobs === 0) {
          await offscreen.closeDocument().catch(() => undefined);
        }
      }
    } else {
      // Firefox MV3 runs background scripts in an event page where Web Workers and Blob URLs work directly.
      const pages: TransientJobItem[] =
        params.source === 'queue'
          ? (await listQueue()).map((q) => ({ blob: q.blob, filename: q.filename }))
          : (params.items ?? []);

      if (pages.length === 0) {
        throw new Error('Queue is empty.');
      }

      const result = await encodeBlobsToPdf(pages, params.settings);
      const blobUrl = URL.createObjectURL(
        new Blob([result.pdfBuffer], { type: 'application/pdf' }),
      );
      try {
        const downloadId = await browser.downloads.download({
          url: blobUrl,
          filename: params.filename,
          saveAs: false,
        });
        await waitForDownloadSettlement(downloadId);
      } finally {
        URL.revokeObjectURL(blobUrl);
      }
    }

    if (params.clearQueueOnSuccess) {
      await clearQueue();
      await syncQueueUiState();
    }
  } finally {
    if (params.source === 'transient') {
      await deleteTransientJob(jobId).catch(() => undefined);
    }
  }
}

async function runHeadlessWebpEncodeAndDownload(params: {
  item: TransientJobItem;
  filename: string;
  settings: EncoderSettings;
}): Promise<void> {
  const jobId = crypto.randomUUID();
  const offscreen = getChromeOffscreen();
  await putTransientJob(jobId, [params.item]);

  try {
    if (offscreen) {
      activeOffscreenJobs += 1;
      const blobUrlsToRevoke: string[] = [];
      try {
        await ensureOffscreenDocument(offscreen);
        const req: OffscreenEncodeWebpRequest = {
          target: 'offscreen',
          type: 'OFFSCREEN_ENCODE_WEBP_JOB',
          source: 'transient',
          jobId,
          settings: params.settings,
        };
        const response = (await browser.runtime.sendMessage(req)) as
          | OffscreenEncodeWebpResponse
          | undefined;

        if (!response || !response.ok || response.pages.length === 0) {
          throw new Error(
            response && !response.ok
              ? response.message
              : 'Offscreen WebP encoding failed without output.',
          );
        }

        for (const page of response.pages) {
          blobUrlsToRevoke.push(page.blobUrl);
        }
        const first = response.pages[0];
        if (!first) {
          throw new Error('Offscreen WebP encoding produced zero pages.');
        }
        const downloadId = await browser.downloads.download({
          url: first.blobUrl,
          filename: params.filename,
          saveAs: false,
        });
        await waitForDownloadSettlement(downloadId);
      } finally {
        for (const blobUrl of blobUrlsToRevoke) {
          const revokeReq: OffscreenRevokeRequest = {
            target: 'offscreen',
            type: 'OFFSCREEN_REVOKE_URL',
            blobUrl,
          };
          await browser.runtime.sendMessage(revokeReq).catch(() => undefined);
        }
        activeOffscreenJobs = Math.max(0, activeOffscreenJobs - 1);
        if (activeOffscreenJobs === 0) {
          await offscreen.closeDocument().catch(() => undefined);
        }
      }
    } else {
      const result = await encodeBlobsToWebp([params.item], params.settings);
      const first = result.pages[0];
      if (!first) {
        throw new Error('WebP encoding produced zero pages.');
      }
      const blobUrl = URL.createObjectURL(
        new Blob([first.webpBuffer], { type: 'image/webp' }),
      );
      try {
        const downloadId = await browser.downloads.download({
          url: blobUrl,
          filename: params.filename,
          saveAs: false,
        });
        await waitForDownloadSettlement(downloadId);
      } finally {
        URL.revokeObjectURL(blobUrl);
      }
    }
  } finally {
    await deleteTransientJob(jobId).catch(() => undefined);
  }
}

async function resolvePickedItems(payloads: PickedImagePayload[]): Promise<
  Array<{ blob: Blob; filename: string; sourceUrl: string }>
> {
  const resolved: Array<{ blob: Blob; filename: string; sourceUrl: string }> = [];
  for (const item of payloads) {
    if (item.dataUrl) {
      const blob = await dataUrlToBlob(item.dataUrl);
      resolved.push({
        blob,
        filename: item.filename || 'image.png',
        sourceUrl: item.url,
      });
    } else {
      const fetched = await fetchImageBlob(item.url, item.filename);
      resolved.push(fetched);
    }
  }
  return resolved;
}

async function launchPickerOnActiveTab(): Promise<void> {
  const tabs = await browser.tabs.query({ active: true, currentWindow: true });
  const activeTab = tabs[0];
  if (!activeTab?.id) {
    throw new Error('No active browser tab found.');
  }
  await browser.scripting.executeScript({
    target: { tabId: activeTab.id },
    files: ['/picker.js'],
  });
}

export default defineBackground({
  type: 'module',
  main() {
    const sidePanel = getChromeSidePanel();
    if (sidePanel) {
      void sidePanel.setPanelBehavior({ openPanelOnActionClick: true }).catch(() => undefined);
    } else {
      const sidebarAction = getFirefoxSidebarAction();
      browser.action.onClicked.addListener(() => {
        void sidebarAction?.toggle?.();
      });
    }

    browser.runtime.onInstalled.addListener(() => {
      void enqueueMenuWork(setupContextMenus).then(() => syncQueueUiState());
    });

    browser.runtime.onStartup.addListener(() => {
      void enqueueMenuWork(setupContextMenus).then(() => syncQueueUiState());
    });

    // Re-sync toolbar badge immediately whenever the MV3 background wakes up.
    void syncQueueUiState();

    browser.contextMenus.onClicked.addListener((info, tab) => {
      void (async () => {
        try {
          if (info.menuItemId === MENU_PICK_IMAGES_ID) {
            if (tab?.id !== undefined) {
              await browser.scripting.executeScript({
                target: { tabId: tab.id },
                files: ['/picker.js'],
              });
            } else {
              await launchPickerOnActiveTab();
            }
            return;
          }

          if (info.menuItemId === MENU_SAVE_NOW_ID) {
            if (!info.srcUrl) {
              throw new Error('No image URL available for clicked element.');
            }
            const fetched = await fetchImageBlob(info.srcUrl);
            const settings = await loadSettings();
            await runHeadlessEncodeAndDownload({
              source: 'transient',
              items: [{ blob: fetched.blob, filename: fetched.filename }],
              filename: buildSinglePdfFilename(fetched.filename),
              settings,
              clearQueueOnSuccess: false,
            });
            return;
          }

          if (info.menuItemId === MENU_SAVE_WEBP_NOW_ID) {
            if (!info.srcUrl) {
              throw new Error('No image URL available for clicked element.');
            }
            const fetched = await fetchImageBlob(info.srcUrl);
            const settings = await loadSettings();
            await runHeadlessWebpEncodeAndDownload({
              item: { blob: fetched.blob, filename: fetched.filename },
              filename: buildWebpFilename(fetched.filename),
              settings,
            });
            return;
          }

          if (info.menuItemId === MENU_ADD_QUEUE_ID) {
            if (!info.srcUrl) {
              throw new Error('No image URL available for clicked element.');
            }
            const fetched = await fetchImageBlob(info.srcUrl);
            await enqueueItems([fetched]);
            await syncQueueUiState();
            return;
          }

          if (info.menuItemId === MENU_BUILD_QUEUE_ID) {
            const count = await countQueue();
            if (count === 0) {
              return;
            }
            const settings = await loadSettings();
            const filename = buildMultiPdfFilename(count, settings.title);
            await runHeadlessEncodeAndDownload({
              source: 'queue',
              filename,
              settings,
              clearQueueOnSuccess: settings.clearQueueAfterExport,
            });
          }
        } catch (err) {
          const message = err instanceof Error ? err.message : String(err);
          await flashErrorBadge(message);
        }
      })();
    });

    browser.runtime.onMessage.addListener((message: unknown) => {
      if (!message || typeof message !== 'object') {
        return;
      }
      const msg = message as Partial<BackgroundRuntimeMessage>;
      if (!msg.type) {
        return;
      }

      if (msg.type === 'QUEUE_SYNC_BADGE') {
        void syncQueueUiState();
        return;
      }

      if (msg.type === 'PICKER_START') {
        void launchPickerOnActiveTab().catch((err) => {
          void flashErrorBadge(err instanceof Error ? err.message : String(err));
        });
        return;
      }

      if (msg.type === 'PICKER_SUBMIT' && Array.isArray(msg.items) && msg.action) {
        const action = msg.action;
        const payloads = msg.items;
        void (async () => {
          try {
            const resolved = await resolvePickedItems(payloads);
            if (resolved.length === 0) {
              return;
            }
            if (action === 'queue') {
              await enqueueItems(resolved);
              await syncQueueUiState();
            } else {
              const settings = await loadSettings();
              const first = resolved[0];
              const filename =
                resolved.length === 1 && first
                  ? buildSinglePdfFilename(first.filename)
                  : buildMultiPdfFilename(resolved.length, settings.title);
              await runHeadlessEncodeAndDownload({
                source: 'transient',
                items: resolved.map((r) => ({ blob: r.blob, filename: r.filename })),
                filename,
                settings,
                clearQueueOnSuccess: false,
              });
            }
          } catch (err) {
            await flashErrorBadge(err instanceof Error ? err.message : String(err));
          }
        })();
      }
    });
  },
});
