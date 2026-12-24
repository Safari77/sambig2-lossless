import { browser } from 'wxt/browser';
import {
  clearAllTransientJobs,
  clearQueue,
  countQueue,
  deleteTransientJob,
  enqueueItems,
  listQueue,
  pruneStaleTransientJobs,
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
  PickerStartResponse,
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
const QUEUE_PAGE_PATH = '/sidepanel.html';
const LAST_WEB_TAB_KEY = 'sambig2_last_web_tab_id';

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

function getContextMenus(): typeof browser.contextMenus | null {
  const menus = (browser as unknown as { contextMenus?: typeof browser.contextMenus })
    .contextMenus;
  return menus && typeof menus.create === 'function' ? menus : null;
}

function getDownloadsApi(): typeof browser.downloads | null {
  const downloads = (browser as unknown as { downloads?: typeof browser.downloads }).downloads;
  return typeof downloads?.download === 'function' ? downloads : null;
}

function getSessionStorage(): typeof browser.storage.local | null {
  const s = (browser.storage as unknown as { session?: typeof browser.storage.local }).session;
  return s && typeof s.get === 'function' && typeof s.set === 'function' ? s : null;
}

function isOwnExtensionUrl(url?: string): boolean {
  if (!url) return false;
  return url.startsWith(browser.runtime.getURL('/'));
}

function isWebTabUrl(url?: string): boolean {
  if (!url) return false;
  return url.startsWith('http://') || url.startsWith('https://');
}

async function setActionBadge(text: string, color: string): Promise<void> {
  const tasks: Promise<unknown>[] = [];
  if (typeof browser.action?.setBadgeBackgroundColor === 'function') {
    tasks.push(browser.action.setBadgeBackgroundColor({ color }));
  }
  if (typeof browser.action?.setBadgeText === 'function') {
    tasks.push(browser.action.setBadgeText({ text }));
  }
  if (tasks.length > 0) {
    await Promise.allSettled(tasks);
  }
}

let menuChain: Promise<void> = Promise.resolve();
let offscreenCreateInFlight: Promise<void> | null = null;
let activeOffscreenJobs = 0;
let lastWebTabId: number | null = null;
let isAndroidPlatformCached: boolean | null = null;

async function isAndroidPlatform(): Promise<boolean> {
  if (isAndroidPlatformCached !== null) {
    return isAndroidPlatformCached;
  }
  try {
    const runtimeAny = browser.runtime as unknown as {
      getPlatformInfo?: () => Promise<{ os?: string }>;
    };
    if (typeof runtimeAny.getPlatformInfo === 'function') {
      const info = await runtimeAny.getPlatformInfo();
      isAndroidPlatformCached = info?.os === 'android';
      return isAndroidPlatformCached;
    }
  } catch {
    // Fall back to user-agent detection when getPlatformInfo is unavailable.
  }
  isAndroidPlatformCached = /Android/i.test(navigator.userAgent);
  return isAndroidPlatformCached;
}

function rememberWebTab(tab?: { id?: number; url?: string }): void {
  if (tab?.id === undefined) return;
  if (tab.url && (isOwnExtensionUrl(tab.url) || !isWebTabUrl(tab.url))) {
    return;
  }
  lastWebTabId = tab.id;
  const session = getSessionStorage();
  if (session) {
    void session.set({ [LAST_WEB_TAB_KEY]: tab.id }).catch(() => undefined);
  }
}

async function readRememberedWebTabId(): Promise<number | null> {
  if (lastWebTabId !== null) {
    return lastWebTabId;
  }
  const session = getSessionStorage();
  if (!session) {
    return null;
  }
  try {
    const stored = await session.get(LAST_WEB_TAB_KEY);
    const val = stored[LAST_WEB_TAB_KEY];
    return typeof val === 'number' ? val : null;
  } catch {
    return null;
  }
}

async function openQueueTab(sourceTab?: { id?: number; url?: string }): Promise<void> {
  rememberWebTab(sourceTab);
  const queueUrl = browser.runtime.getURL(QUEUE_PAGE_PATH);
  try {
    const existingTabs = await browser.tabs.query({ url: queueUrl, currentWindow: true });
    const existing = existingTabs.find((t) => t.id !== undefined);
    if (existing?.id !== undefined) {
      await browser.tabs.update(existing.id, { active: true });
      return;
    }
  } catch {
    // Fall through to opening a new tab.
  }
  await browser.tabs.create({ url: queueUrl });
}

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
  const contextMenus = getContextMenus();
  if (!contextMenus) {
    return;
  }

  const count = await countQueue();
  await contextMenus.removeAll();

  contextMenus.create({
    id: MENU_PARENT_ID,
    title: 'sambig2 JBIG2 PDF',
    contexts: ['image'],
  });

  contextMenus.create({
    id: MENU_SAVE_NOW_ID,
    parentId: MENU_PARENT_ID,
    title: 'Save image as JBIG2 PDF',
    contexts: ['image'],
  });

  contextMenus.create({
    id: MENU_SAVE_WEBP_NOW_ID,
    parentId: MENU_PARENT_ID,
    title: 'Save image as Lossless WebP',
    contexts: ['image'],
  });

  contextMenus.create({
    id: MENU_ADD_QUEUE_ID,
    parentId: MENU_PARENT_ID,
    title: 'Add image to JBIG2 PDF queue',
    contexts: ['image'],
  });

  contextMenus.create({
    id: MENU_BUILD_QUEUE_ID,
    parentId: MENU_PARENT_ID,
    title: formatBuildMenuTitle(count),
    contexts: ['image'],
    enabled: count > 0,
  });

  contextMenus.create({
    id: MENU_PICK_IMAGES_ID,
    title: 'Pick multiple images on this page...',
    contexts: ['page', 'image'],
  });
}

async function syncQueueUiState(): Promise<number> {
  const count = await countQueue();
  const badgeText = count > 0 ? String(count) : '';

  await setActionBadge(badgeText, BADGE_BG_COLOR);

  const contextMenus = getContextMenus();
  if (contextMenus) {
    await enqueueMenuWork(async () => {
      try {
        await contextMenus.update(MENU_BUILD_QUEUE_ID, {
          title: formatBuildMenuTitle(count),
          enabled: count > 0,
        });
      } catch {
        await setupContextMenus();
      }
    });
  }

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
  await setActionBadge('ERR', BADGE_ERR_COLOR);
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
  const downloadsApi = getDownloadsApi();
  if (!downloadsApi || typeof downloadsApi.onChanged?.addListener !== 'function') {
    return Promise.resolve();
  }
  return new Promise((resolve) => {
    let done = false;
    const finish = () => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      downloadsApi.onChanged.removeListener(onChanged);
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
    downloadsApi.onChanged.addListener(onChanged);
  });
}

async function saveOrOpenBlobUrl(blobUrl: string, filename: string): Promise<void> {
  const android = await isAndroidPlatform();
  const downloadsApi = android ? null : getDownloadsApi();
  if (downloadsApi) {
    try {
      const downloadId = await downloadsApi.download({
        url: blobUrl,
        filename,
        saveAs: false,
      });
      await waitForDownloadSettlement(downloadId);
    } finally {
      URL.revokeObjectURL(blobUrl);
    }
    return;
  }

  // Firefox for Android stalls on browser.downloads.download for blob: URLs; open in a tab.
  await browser.tabs.create({ url: blobUrl });
  setTimeout(() => {
    URL.revokeObjectURL(blobUrl);
  }, DOWNLOAD_SETTLE_TIMEOUT_MS);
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
      await saveOrOpenBlobUrl(blobUrl, params.filename);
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
      await saveOrOpenBlobUrl(blobUrl, params.filename);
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

async function launchPickerOnTargetTab(senderTabId?: number): Promise<void> {
  let targetTabId: number | null = null;
  let shouldActivateTarget = false;

  if (senderTabId === undefined) {
    const activeTabs = await browser.tabs.query({ active: true, currentWindow: true });
    const activeTab = activeTabs[0];
    if (activeTab?.id !== undefined && !isOwnExtensionUrl(activeTab.url)) {
      targetTabId = activeTab.id;
    }
  }

  if (targetTabId === null) {
    const rememberedId = await readRememberedWebTabId();
    if (rememberedId !== null && rememberedId !== senderTabId) {
      const candidate = await browser.tabs.get(rememberedId).catch(() => null);
      if (candidate?.id !== undefined && !isOwnExtensionUrl(candidate.url)) {
        targetTabId = candidate.id;
        shouldActivateTarget = true;
      }
    }
  }

  if (targetTabId === null) {
    const windowTabs = await browser.tabs.query({ currentWindow: true });
    const candidates = windowTabs
      .filter(
        (tab) =>
          tab.id !== undefined &&
          tab.id !== senderTabId &&
          !isOwnExtensionUrl(tab.url) &&
          (!tab.url || isWebTabUrl(tab.url)),
      )
      .sort((a, b) => (b.lastAccessed ?? 0) - (a.lastAccessed ?? 0));
    const fallback = candidates[0];
    if (fallback?.id !== undefined) {
      targetTabId = fallback.id;
      shouldActivateTarget = true;
    }
  }

  if (targetTabId === null) {
    throw new Error('No open web page tab found. Open a webpage first, then tap "Pick on Page".');
  }

  if (shouldActivateTarget) {
    await browser.tabs.update(targetTabId, { active: true });
  }

  await browser.scripting.executeScript({
    target: { tabId: targetTabId },
    files: ['/picker.js'],
  });
}

export default defineBackground({
  type: 'module',
  main() {
    const sidePanel = getChromeSidePanel();
    const sidebarAction = getFirefoxSidebarAction();
    if (sidePanel) {
      void sidePanel.setPanelBehavior({ openPanelOnActionClick: true }).catch(() => undefined);
    } else {
      browser.action.onClicked.addListener((tab) => {
        if (sidebarAction) {
          rememberWebTab(tab);
          // Call synchronously inside onClicked to satisfy Firefox's user-gesture requirement.
          Promise.resolve(sidebarAction.toggle?.()).catch(() => {
            void openQueueTab(tab);
          });
        } else {
          void openQueueTab(tab);
        }
      });
    }

    const TRANSIENT_JOB_MAX_AGE_MS = 60 * 60 * 1000;

    browser.runtime.onInstalled.addListener(() => {
      void clearAllTransientJobs().catch(() => undefined);
      void enqueueMenuWork(setupContextMenus).then(() => syncQueueUiState());
    });

    browser.runtime.onStartup.addListener(() => {
      void clearAllTransientJobs().catch(() => undefined);
      void enqueueMenuWork(setupContextMenus).then(() => syncQueueUiState());
    });

    // Re-sync toolbar badge and prune orphaned transient jobs whenever the MV3 background wakes up.
    void pruneStaleTransientJobs(TRANSIENT_JOB_MAX_AGE_MS).catch(() => undefined);
    void syncQueueUiState();

    const contextMenus = getContextMenus();
    if (contextMenus) {
      contextMenus.onClicked.addListener((info, tab) => {
        void (async () => {
          try {
            if (info.menuItemId === MENU_PICK_IMAGES_ID) {
              if (tab?.id !== undefined) {
                await browser.scripting.executeScript({
                  target: { tabId: tab.id },
                  files: ['/picker.js'],
                });
              } else {
                await launchPickerOnTargetTab();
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
    }

    browser.runtime.onMessage.addListener((message: unknown, sender, sendResponse) => {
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
        void launchPickerOnTargetTab(sender.tab?.id)
          .then(() => {
            sendResponse({ ok: true } satisfies PickerStartResponse);
          })
          .catch((err) => {
            const detail = err instanceof Error ? err.message : String(err);
            void flashErrorBadge(detail);
            sendResponse({ ok: false, message: detail } satisfies PickerStartResponse);
          });
        return true;
      }

      if (msg.type === 'PICKER_SUBMIT' && Array.isArray(msg.items) && msg.action) {
        const action = msg.action;
        const payloads = msg.items;
        rememberWebTab(sender.tab);
        void (async () => {
          try {
            const resolved = await resolvePickedItems(payloads);
            if (resolved.length === 0) {
              return;
            }
            if (action === 'queue') {
              await enqueueItems(resolved);
              await syncQueueUiState();
              if (!sidePanel && !sidebarAction) {
                await openQueueTab(sender.tab);
              }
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
