import { browser } from 'wxt/browser';
import {
  clearQueue,
  enqueueItems,
  listQueue,
  removeQueueItem,
  reorderQueue,
  type NewQueueInput,
} from '../../lib/db';
import { encodeBlobsToPdf, encodeBlobsToWebp } from '../../lib/encode-client';
import {
  buildMultiPdfFilename,
  buildSinglePdfFilename,
  deduplicateWebpFilenames,
  formatBytes,
} from '../../lib/filename';
import { PreviewClient } from '../../lib/preview-client';
import {
  WOLF_WINDOW_MAX,
  WOLF_WINDOW_MIN,
  loadSettings,
  sanitizeSettings,
  saveSettings,
} from '../../lib/settings';
import type {
  BackgroundRuntimeMessage,
  BinarizeMode,
  EncoderSettings,
  EncodingMode,
  GrayscaleMode,
  PickerStartResponse,
  QueueItem,
  ResidualStrategy,
  WebpMode,
  WorkerProgressMessage,
} from '../../lib/types';
import { DEFAULT_ENCODER_SETTINGS } from '../../lib/types';

function mustEl<T extends HTMLElement>(id: string): T {
  const el = document.getElementById(id);
  if (!el) {
    throw new Error(`Missing required UI element #${id}`);
  }
  return el as T;
}

const queueCountPill = mustEl<HTMLSpanElement>('queue-count-pill');
const pickPageBtn = mustEl<HTMLButtonElement>('pick-page-btn');
const openTabBtn = mustEl<HTMLButtonElement>('open-tab-btn');
const dropzone = mustEl<HTMLElement>('dropzone');
const fileInput = mustEl<HTMLInputElement>('file-input');
const browseBtn = mustEl<HTMLButtonElement>('browse-btn');
const clearBtn = mustEl<HTMLButtonElement>('clear-btn');
const emptyState = mustEl<HTMLDivElement>('empty-state');
const queueList = mustEl<HTMLUListElement>('queue-list');
const buildBtn = mustEl<HTMLButtonElement>('build-btn');
const optWebpMode = mustEl<HTMLSelectElement>('opt-webp-mode');
const buildWebpBtn = mustEl<HTMLButtonElement>('build-webp-btn');

const optGrayscaleMode = mustEl<HTMLSelectElement>('opt-grayscale-mode');
const grayscaleAutoDetected = mustEl<HTMLParagraphElement>('grayscale-auto-detected');
const optAlphaMatte = mustEl<HTMLInputElement>('opt-alpha-matte');
const optInvert = mustEl<HTMLInputElement>('opt-invert');
const optDcciEnabled = mustEl<HTMLInputElement>('opt-dcci-enabled');
const dcciPresets = mustEl<HTMLDivElement>('dcci-presets');
const optDcciPresetCrisp = mustEl<HTMLButtonElement>('opt-dcci-preset-crisp');
const optDcciPresetNoisy = mustEl<HTMLButtonElement>('opt-dcci-preset-noisy');
const dcciFields = mustEl<HTMLDivElement>('dcci-fields');
const optDcciZoom = mustEl<HTMLSelectElement>('opt-dcci-zoom');
const optDcciThresholdRange = mustEl<HTMLInputElement>('opt-dcci-threshold-range');
const optDcciThreshold = mustEl<HTMLInputElement>('opt-dcci-threshold');
const optDcciExponentRange = mustEl<HTMLInputElement>('opt-dcci-exponent-range');
const optDcciExponent = mustEl<HTMLInputElement>('opt-dcci-exponent');
const dcciWolfHint = mustEl<HTMLParagraphElement>('dcci-wolf-hint');

const optBinarize = mustEl<HTMLSelectElement>('opt-binarize');
const wolfFields = mustEl<HTMLDivElement>('wolf-fields');
const optWolfWindowRange = mustEl<HTMLInputElement>('opt-wolf-window-range');
const optWolfWindow = mustEl<HTMLInputElement>('opt-wolf-window');
const optWolfKRange = mustEl<HTMLInputElement>('opt-wolf-k-range');
const optWolfK = mustEl<HTMLInputElement>('opt-wolf-k');
const optWolfReset = mustEl<HTMLButtonElement>('opt-wolf-reset');
const thresholdField = mustEl<HTMLDivElement>('threshold-field');
const optThresholdRange = mustEl<HTMLInputElement>('opt-threshold-range');
const optThreshold = mustEl<HTMLInputElement>('opt-threshold');
const optMode = mustEl<HTMLSelectElement>('opt-mode');
const optResidual = mustEl<HTMLSelectElement>('opt-residual');
const optDpi = mustEl<HTMLInputElement>('opt-dpi');
const optDespeckleEnabled = mustEl<HTMLInputElement>('opt-despeckle-enabled');
const optDespeckleArea = mustEl<HTMLInputElement>('opt-despeckle-area');
const optInlineRefinement = mustEl<HTMLInputElement>('opt-inline-refinement');
const optTpgdon = mustEl<HTMLInputElement>('opt-tpgdon');
const optClearAfter = mustEl<HTMLInputElement>('opt-clear-after');
const optTitle = mustEl<HTMLInputElement>('opt-title');
const optAuthor = mustEl<HTMLInputElement>('opt-author');

const previewPanel = mustEl<HTMLDetailsElement>('preview-panel');
const previewBusy = mustEl<HTMLSpanElement>('preview-busy');
const previewPinBtn = mustEl<HTMLButtonElement>('preview-pin-btn');
const previewEmpty = mustEl<HTMLDivElement>('preview-empty');
const previewContent = mustEl<HTMLDivElement>('preview-content');
const previewPageSelect = mustEl<HTMLSelectElement>('preview-page-select');
const previewViewBin = mustEl<HTMLButtonElement>('preview-view-bin');
const previewViewSplit = mustEl<HTMLButtonElement>('preview-view-split');
const previewViewOrig = mustEl<HTMLButtonElement>('preview-view-orig');
const previewZoomBtn = mustEl<HTMLButtonElement>('preview-zoom-btn');
const previewViewport = mustEl<HTMLDivElement>('preview-viewport');
const previewCanvas = mustEl<HTMLCanvasElement>('preview-canvas');
const previewSplitRow = mustEl<HTMLLabelElement>('preview-split-row');
const previewSplitRange = mustEl<HTMLInputElement>('preview-split-range');
const previewStats = mustEl<HTMLDivElement>('preview-stats');
const previewError = mustEl<HTMLDivElement>('preview-error');

const statusBox = mustEl<HTMLDivElement>('status-box');
const statusText = mustEl<HTMLSpanElement>('status-text');
const statusPct = mustEl<HTMLSpanElement>('status-pct');
const progressBar = mustEl<HTMLDivElement>('progress-bar');
const resultBox = mustEl<HTMLDivElement>('result-box');
const errorBox = mustEl<HTMLDivElement>('error-box');

const thumbUrls = new Map<string, string>();
const activeExportBlobUrls: string[] = [];
const previewClient = new PreviewClient();
const narrowViewportQuery = window.matchMedia('(max-width: 760px)');
const WOLF_SLIDER_MAX = 200;

type PreviewViewMode = 'binarized' | 'split' | 'original';

interface ExportDownloadLink {
  blobUrl: string;
  filename: string;
}

let queueItems: QueueItem[] = [];
let currentSettings: EncoderSettings = { ...DEFAULT_ENCODER_SETTINGS };
let isBusy = false;
let busyKind: 'pdf' | 'webp' | null = null;
let draggedId: string | null = null;
let lastPreviewDetectedGrayscale: string | null = null;
let isAndroidPlatformCached: boolean | null = null;
let previewPinUserOverride: boolean | null = null;
let isPreviewPinned = narrowViewportQuery.matches;

let selectedPreviewId: string | null = null;
let previewViewMode: PreviewViewMode = 'binarized';
let previewZoom1x = false;
let previewSplitPct = 50;
let previewBinItemId: string | null = null;
let previewBinBitmap: ImageBitmap | null = null;
let previewOrigItemId: string | null = null;
let previewOrigBitmap: ImageBitmap | null = null;
let previewDebounceTimer: number | null = null;
let previewEpoch = 0;
let previewNeedsRefresh = false;

function clampNumber(val: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, val));
}

function sliderPosToWolfWindow(pos: number): number {
  const u = clampNumber(pos, 0, WOLF_SLIDER_MAX) / WOLF_SLIDER_MAX;
  const curved = 0.08 * u + 0.92 * u * u * u;
  const raw = Math.round(WOLF_WINDOW_MIN + (WOLF_WINDOW_MAX - WOLF_WINDOW_MIN) * curved);
  const odd = raw % 2 === 0 ? raw + 1 : raw;
  return clampNumber(odd, WOLF_WINDOW_MIN, WOLF_WINDOW_MAX);
}

function wolfWindowToSliderPos(windowSize: number): number {
  const target = clampNumber(Math.round(windowSize), WOLF_WINDOW_MIN, WOLF_WINDOW_MAX);
  let lo = 0;
  let hi = WOLF_SLIDER_MAX;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (sliderPosToWolfWindow(mid) < target) {
      lo = mid + 1;
    } else {
      hi = mid;
    }
  }
  if (
    lo > 0 &&
    Math.abs(sliderPosToWolfWindow(lo - 1) - target) <=
      Math.abs(sliderPosToWolfWindow(lo) - target)
  ) {
    return lo - 1;
  }
  return lo;
}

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

function revokeActiveExportUrls(): void {
  for (const url of activeExportBlobUrls) {
    URL.revokeObjectURL(url);
  }
  activeExportBlobUrls.length = 0;
}

function updatePreviewPinUi(): void {
  previewPanel.classList.toggle('pinned', isPreviewPinned);
  previewPinBtn.setAttribute('aria-pressed', String(isPreviewPinned));
  previewPinBtn.textContent = isPreviewPinned ? 'Pinned' : 'Pin';
  previewPinBtn.title = isPreviewPinned
    ? 'Unpin preview from top of screen'
    : 'Pin preview to top while scrolling settings';
}

function renderExportResult(summary: string, links: ExportDownloadLink[]): void {
  resultBox.replaceChildren();
  const summaryEl = document.createElement('div');
  summaryEl.textContent = summary;
  resultBox.append(summaryEl);

  if (links.length > 0) {
    const linksRow = document.createElement('div');
    linksRow.className = 'result-links';
    for (const item of links) {
      const anchor = document.createElement('a');
      anchor.className = 'result-download-link';
      anchor.href = item.blobUrl;
      anchor.download = item.filename;
      anchor.rel = 'noopener';
      anchor.textContent = `Download ${item.filename}`;
      linksRow.append(anchor);
    }
    resultBox.append(linksRow);
  }

  resultBox.hidden = false;
}

function closePreviewBitmaps(): void {
  if (previewBinBitmap !== null) {
    previewBinBitmap.close();
    previewBinBitmap = null;
  }
  previewBinItemId = null;
  if (previewOrigBitmap !== null) {
    previewOrigBitmap.close();
    previewOrigBitmap = null;
  }
  previewOrigItemId = null;
}

function cleanupUiResources(): void {
  revokeAllThumbs();
  revokeActiveExportUrls();
  if (previewDebounceTimer !== null) {
    clearTimeout(previewDebounceTimer);
    previewDebounceTimer = null;
  }
  closePreviewBitmaps();
  previewClient.dispose();
}

function revokeAllThumbs(): void {
  for (const url of thumbUrls.values()) {
    URL.revokeObjectURL(url);
  }
  thumbUrls.clear();
}

function getThumbUrl(item: QueueItem): string {
  const existing = thumbUrls.get(item.id);
  if (existing) {
    return existing;
  }
  const url = URL.createObjectURL(item.blob);
  thumbUrls.set(item.id, url);
  return url;
}

function syncThumbUrls(items: QueueItem[]): void {
  const activeIds = new Set(items.map((item) => item.id));
  for (const [id, url] of thumbUrls.entries()) {
    if (!activeIds.has(id)) {
      URL.revokeObjectURL(url);
      thumbUrls.delete(id);
    }
  }
}

async function notifyBadgeSync(): Promise<void> {
  try {
    await browser.runtime.sendMessage({
      type: 'QUEUE_SYNC_BADGE',
    } satisfies BackgroundRuntimeMessage);
  } catch {
    // Background worker may wake up or ignore if unavailable.
  }
}

function updateButtons(): void {
  const count = queueItems.length;
  const noun = count === 1 ? 'page' : 'pages';
  queueCountPill.textContent = `${count} ${noun}`;
  buildBtn.textContent =
    isBusy && busyKind === 'pdf'
      ? 'Encoding JBIG2 PDF/A-2b...'
      : `Build PDF/A-2b (${count} ${noun})`;
  buildBtn.disabled = isBusy || count === 0;
  buildWebpBtn.textContent =
    isBusy && busyKind === 'webp'
      ? 'Encoding Lossless WebP...'
      : `Save Lossless WebP (${count} ${noun})`;
  buildWebpBtn.disabled = isBusy || count === 0;
  optWebpMode.disabled = isBusy;
  clearBtn.disabled = isBusy || count === 0;
}

function renderQueue(): void {
  syncThumbUrls(queueItems);
  queueList.replaceChildren();
  emptyState.hidden = queueItems.length > 0;

  queueItems.forEach((item, index) => {
    const li = document.createElement('li');
    li.className = 'queue-item';
    if (item.id === selectedPreviewId) {
      li.classList.add('selected');
    }
    li.draggable = !isBusy;
    li.dataset.id = item.id;

    const indexEl = document.createElement('span');
    indexEl.className = 'item-index';
    indexEl.textContent = String(index + 1);

    const img = document.createElement('img');
    img.className = 'item-thumb';
    img.src = getThumbUrl(item);
    img.alt = item.filename;

    const meta = document.createElement('div');
    meta.className = 'item-meta';

    const nameEl = document.createElement('div');
    nameEl.className = 'item-name';
    nameEl.textContent = item.filename;
    nameEl.title = item.filename;

    const subEl = document.createElement('div');
    subEl.className = 'item-sub';
    subEl.textContent = `${formatBytes(item.blob.size)}${item.sourceUrl === 'local-file' ? ' · local' : ''}`;
    meta.append(nameEl, subEl);

    const controls = document.createElement('div');
    controls.className = 'item-controls';

    const upBtn = document.createElement('button');
    upBtn.type = 'button';
    upBtn.className = 'icon-btn';
    upBtn.textContent = '↑';
    upBtn.title = 'Move page up';
    upBtn.disabled = isBusy || index === 0;
    upBtn.addEventListener('click', () => {
      void moveItem(index, index - 1);
    });

    const downBtn = document.createElement('button');
    downBtn.type = 'button';
    downBtn.className = 'icon-btn';
    downBtn.textContent = '↓';
    downBtn.title = 'Move page down';
    downBtn.disabled = isBusy || index === queueItems.length - 1;
    downBtn.addEventListener('click', () => {
      void moveItem(index, index + 1);
    });

    const removeBtn = document.createElement('button');
    removeBtn.type = 'button';
    removeBtn.className = 'icon-btn remove';
    removeBtn.textContent = '×';
    removeBtn.title = 'Remove page';
    removeBtn.disabled = isBusy;
    removeBtn.addEventListener('click', () => {
      void handleRemove(item.id);
    });

    controls.append(upBtn, downBtn, removeBtn);
    li.append(indexEl, img, meta, controls);

    li.addEventListener('click', (event) => {
      const target = event.target;
      if (target instanceof HTMLElement && target.closest('.item-controls')) {
        return;
      }
      selectPreviewItem(item.id);
    });

    li.addEventListener('dragstart', (event) => {
      if (isBusy) {
        event.preventDefault();
        return;
      }
      draggedId = item.id;
      li.classList.add('dragging');
      if (event.dataTransfer) {
        event.dataTransfer.effectAllowed = 'move';
        event.dataTransfer.setData('text/plain', item.id);
      }
    });

    li.addEventListener('dragover', (event) => {
      if (!draggedId || draggedId === item.id) return;
      event.preventDefault();
      li.classList.add('drag-over');
    });

    li.addEventListener('dragleave', () => {
      li.classList.remove('drag-over');
    });

    li.addEventListener('drop', (event) => {
      event.preventDefault();
      li.classList.remove('drag-over');
      if (!draggedId || draggedId === item.id) return;
      const fromIdx = queueItems.findIndex((entry) => entry.id === draggedId);
      const toIdx = queueItems.findIndex((entry) => entry.id === item.id);
      if (fromIdx >= 0 && toIdx >= 0) {
        void moveItem(fromIdx, toIdx);
      }
    });

    li.addEventListener('dragend', () => {
      draggedId = null;
      li.classList.remove('dragging');
      for (const node of queueList.querySelectorAll('.drag-over')) {
        node.classList.remove('drag-over');
      }
    });

    queueList.appendChild(li);
  });

  updateButtons();
}

function syncPreviewPageSelect(): void {
  previewPageSelect.replaceChildren();
  queueItems.forEach((item, index) => {
    const option = document.createElement('option');
    option.value = item.id;
    option.textContent = `${index + 1}. ${item.filename}`;
    previewPageSelect.appendChild(option);
  });

  if (selectedPreviewId !== null && queueItems.some((item) => item.id === selectedPreviewId)) {
    previewPageSelect.value = selectedPreviewId;
  }
}

function selectPreviewItem(itemId: string): void {
  if (selectedPreviewId === itemId) {
    if (previewPanel.open && previewNeedsRefresh) {
      schedulePreview(0);
    }
    return;
  }
  if (!queueItems.some((item) => item.id === itemId)) {
    return;
  }
  selectedPreviewId = itemId;
  syncPreviewPageSelect();
  renderQueue();
  schedulePreview(0);
}

async function refreshQueue(): Promise<void> {
  const prevSelected = selectedPreviewId;
  queueItems = await listQueue();

  if (queueItems.length === 0) {
    selectedPreviewId = null;
    closePreviewBitmaps();
    previewClient.clearCache();
  } else if (prevSelected === null || !queueItems.some((item) => item.id === prevSelected)) {
    selectedPreviewId = queueItems[0]?.id ?? null;
  }

  syncPreviewPageSelect();
  renderQueue();

  if (selectedPreviewId === null) {
    lastPreviewDetectedGrayscale = null;
    updateAutoGrayscaleNote();
    previewEmpty.hidden = false;
    previewContent.hidden = true;
    previewBusy.hidden = true;
    previewError.hidden = true;
    previewStats.textContent = '';
    previewNeedsRefresh = false;
  } else if (prevSelected !== selectedPreviewId) {
    schedulePreview(0);
  }
}

async function moveItem(fromIdx: number, toIdx: number): Promise<void> {
  if (fromIdx === toIdx || fromIdx < 0 || toIdx < 0) return;
  const reordered = [...queueItems];
  const [moved] = reordered.splice(fromIdx, 1);
  if (!moved) return;
  reordered.splice(toIdx, 0, moved);
  queueItems = reordered;
  renderQueue();
  await reorderQueue(reordered.map((item) => item.id));
  await notifyBadgeSync();
}

async function handleRemove(id: string): Promise<void> {
  await removeQueueItem(id);
  await refreshQueue();
  await notifyBadgeSync();
}

async function addLocalFiles(files: FileList | File[]): Promise<void> {
  const inputs: NewQueueInput[] = [];
  for (const file of files) {
    if (!file.type.startsWith('image/') && !/\.(png|jpe?g|webp|avif|gif|bmp|tiff?)$/i.test(file.name)) {
      continue;
    }
    inputs.push({
      blob: file,
      filename: file.name || 'image.png',
      sourceUrl: 'local-file',
    });
  }

  if (inputs.length === 0) {
    return;
  }

  errorBox.hidden = true;
  await enqueueItems(inputs);
  await refreshQueue();
  await notifyBadgeSync();
}

function scaledWolfWindowSize(baseWindow: number, zoomRatio: number): number {
  return (Math.max(1, Math.round(baseWindow)) * Math.max(1, Math.round(zoomRatio))) | 1;
}

function updateAutoGrayscaleNote(): void {
  if (optGrayscaleMode.value !== 'auto') {
    grayscaleAutoDetected.hidden = true;
    grayscaleAutoDetected.textContent = '';
    return;
  }
  grayscaleAutoDetected.hidden = false;
  if (lastPreviewDetectedGrayscale) {
    grayscaleAutoDetected.textContent = `Auto detected mode: ${formatGrayscaleLabel(
      lastPreviewDetectedGrayscale,
    )} (using your Matte & Invert settings).`;
  } else {
    grayscaleAutoDetected.textContent =
      'Auto selects mode per image (using your Matte & Invert settings).';
  }
}

function updateControlStates(): void {
  const mode = optBinarize.value as BinarizeMode;
  wolfFields.hidden = mode === 'threshold';
  thresholdField.hidden = mode !== 'threshold';
  optDespeckleArea.disabled = !optDespeckleEnabled.checked;
  updateAutoGrayscaleNote();

  const dcciOn = optDcciEnabled.checked;
  dcciFields.hidden = !dcciOn;
  dcciPresets.hidden = !dcciOn;
  if (dcciOn) {
    const baseWin = clampNumber(
      Math.round(Number(optWolfWindow.value) || 15),
      WOLF_WINDOW_MIN,
      WOLF_WINDOW_MAX,
    );
    const zoom = Math.max(2, Math.round(Number(optDcciZoom.value) || 2));
    const scaled = scaledWolfWindowSize(baseWin, zoom);
    dcciWolfHint.textContent = `Wolf-Jolion window auto-scales from ${baseWin}×${baseWin} to ${scaled}×${scaled} at ${zoom}×.`;
  } else {
    dcciWolfHint.textContent = '';
  }

  const isGenericOnly = (optMode.value as EncodingMode) === 'genericOnly';
  optResidual.disabled = isGenericOnly;
  optInlineRefinement.disabled = isGenericOnly;
}

function readFormSettings(): EncoderSettings {
  const dpiParsed = optDpi.value.trim().length > 0 ? Number(optDpi.value) : null;
  return sanitizeSettings({
    grayscaleMode: optGrayscaleMode.value as GrayscaleMode,
    alphaMatte: Number(optAlphaMatte.value),
    invert: optInvert.checked,
    dcciEnabled: optDcciEnabled.checked,
    dcciThreshold: Number(optDcciThreshold.value),
    dcciExponent: Number(optDcciExponent.value),
    dcciZoomRatio: Number(optDcciZoom.value),
    webpMode: optWebpMode.value as WebpMode,
    binarize: optBinarize.value as BinarizeMode,
    wolfWindowSize: Number(optWolfWindow.value),
    wolfK: Number(optWolfK.value),
    threshold: Number(optThreshold.value),
    despeckleEnabled: optDespeckleEnabled.checked,
    despeckleArea: Number(optDespeckleArea.value),
    mode: optMode.value as EncodingMode,
    residual: optResidual.value as ResidualStrategy,
    inlineRefinement: optInlineRefinement.checked,
    tpgdon: optTpgdon.checked,
    dpi: dpiParsed,
    title: optTitle.value,
    author: optAuthor.value,
    clearQueueAfterExport: optClearAfter.checked,
  });
}

function applySettingsToForm(settings: EncoderSettings): void {
  optGrayscaleMode.value = settings.grayscaleMode;
  optAlphaMatte.value = String(settings.alphaMatte);
  optInvert.checked = settings.invert;
  optDcciEnabled.checked = settings.dcciEnabled;
  optDcciZoom.value = String(settings.dcciZoomRatio);
  optDcciThreshold.value = String(settings.dcciThreshold);
  optDcciThresholdRange.value = String(clampNumber(settings.dcciThreshold, 1.0, 2.0));
  optDcciExponent.value = String(settings.dcciExponent);
  optDcciExponentRange.value = String(clampNumber(settings.dcciExponent, 0, 10));
  optWebpMode.value = settings.webpMode;
  optBinarize.value = settings.binarize;
  optWolfWindow.value = String(settings.wolfWindowSize);
  optWolfWindowRange.value = String(wolfWindowToSliderPos(settings.wolfWindowSize));
  optWolfK.value = String(settings.wolfK);
  optWolfKRange.value = String(clampNumber(settings.wolfK, -0.5, 1.0));
  optThreshold.value = String(settings.threshold);
  optThresholdRange.value = String(clampNumber(settings.threshold, 0, 255));
  optMode.value = settings.mode;
  optResidual.value = settings.residual;
  optDpi.value = settings.dpi !== null ? String(settings.dpi) : '';
  optDespeckleEnabled.checked = settings.despeckleEnabled;
  optDespeckleArea.value = String(settings.despeckleArea);
  optInlineRefinement.checked = settings.inlineRefinement;
  optTpgdon.checked = settings.tpgdon;
  optClearAfter.checked = settings.clearQueueAfterExport;
  optTitle.value = settings.title;
  optAuthor.value = settings.author;
  updateControlStates();
}

async function persistFormSettings(): Promise<void> {
  currentSettings = await saveSettings(readFormSettings());
  updateControlStates();
}

function updatePreviewToolbarUi(): void {
  const buttons: Array<[HTMLButtonElement, PreviewViewMode]> = [
    [previewViewBin, 'binarized'],
    [previewViewSplit, 'split'],
    [previewViewOrig, 'original'],
  ];
  for (const [btn, mode] of buttons) {
    const active = previewViewMode === mode;
    btn.classList.toggle('active', active);
    btn.setAttribute('aria-pressed', active ? 'true' : 'false');
  }
  previewSplitRow.hidden = previewViewMode !== 'split';
  previewCanvas.classList.toggle('split-draggable', previewViewMode === 'split');

  previewViewport.classList.toggle('zoom-1x', previewZoom1x);
  previewZoomBtn.textContent = previewZoom1x ? '1:1' : 'Fit';
  previewZoomBtn.setAttribute('aria-pressed', previewZoom1x ? 'true' : 'false');
}

function drawPreviewCanvas(): void {
  const activeId = selectedPreviewId;
  const binBmp = activeId !== null && previewBinItemId === activeId ? previewBinBitmap : null;
  const origBmp = activeId !== null && previewOrigItemId === activeId ? previewOrigBitmap : null;
  const refBmp =
    previewViewMode === 'original' ? (origBmp ?? binBmp) : (binBmp ?? origBmp);

  if (!refBmp) {
    return;
  }

  const w = refBmp.width;
  const h = refBmp.height;
  if (previewCanvas.width !== w || previewCanvas.height !== h) {
    previewCanvas.width = w;
    previewCanvas.height = h;
  }

  if (previewZoom1x) {
    previewCanvas.style.width = `${w}px`;
    previewCanvas.style.height = `${h}px`;
    previewCanvas.style.aspectRatio = '';
  } else {
    previewCanvas.style.width = '';
    previewCanvas.style.height = '';
    previewCanvas.style.aspectRatio = `${w} / ${h}`;
  }

  const ctx = previewCanvas.getContext('2d');
  if (!ctx) {
    return;
  }

  // Flatten transparent regions onto the configured alpha matte for Original/Split preview.
  const matte = clampNumber(Math.round(Number(optAlphaMatte.value) || 255), 0, 255);
  ctx.fillStyle = `rgb(${matte}, ${matte}, ${matte})`;
  ctx.fillRect(0, 0, w, h);

  if (previewViewMode === 'binarized') {
    if (binBmp) {
      ctx.drawImage(binBmp, 0, 0, w, h);
    }
    return;
  }

  if (previewViewMode === 'original') {
    if (origBmp) {
      ctx.drawImage(origBmp, 0, 0, w, h);
    }
    return;
  }

  const splitX = Math.round((w * previewSplitPct) / 100);
  if (origBmp && splitX > 0) {
    ctx.save();
    ctx.beginPath();
    ctx.rect(0, 0, splitX, h);
    ctx.clip();
    ctx.drawImage(origBmp, 0, 0, w, h);
    ctx.restore();
  }

  if (binBmp && splitX < w) {
    ctx.save();
    ctx.beginPath();
    ctx.rect(splitX, 0, w - splitX, h);
    ctx.clip();
    ctx.drawImage(binBmp, 0, 0, w, h);
    ctx.restore();
  }

  const scale = previewCanvas.clientWidth > 0 ? w / previewCanvas.clientWidth : 1;
  const lineWidth = Math.max(1, Math.round(2 * scale));
  ctx.fillStyle = '#2563eb';
  ctx.fillRect(clampNumber(splitX - Math.floor(lineWidth / 2), 0, Math.max(0, w - lineWidth)), 0, lineWidth, h);
}

async function ensureOrigBitmap(item: QueueItem, epoch: number): Promise<void> {
  if (previewOrigItemId === item.id && previewOrigBitmap !== null) {
    return;
  }
  const bmp = await createImageBitmap(item.blob, { imageOrientation: 'from-image' });
  if (epoch !== previewEpoch || selectedPreviewId !== item.id) {
    bmp.close();
    return;
  }
  if (previewOrigBitmap !== null) {
    previewOrigBitmap.close();
  }
  previewOrigBitmap = bmp;
  previewOrigItemId = item.id;
}

function formatGrayscaleLabel(mode: string): string {
  switch (mode) {
    case 'auto':
      return 'Auto';
    case 'bt709':
      return 'BT.709';
    case 'bt601':
      return 'BT.601';
    case 'minChannel':
      return 'MinCh';
    case 'maxChannel':
      return 'MaxCh';
    case 'redChannel':
      return 'Red';
    case 'greenChannel':
      return 'Green';
    case 'blueChannel':
      return 'Blue';
    case 'autoPca':
      return 'Auto PCA';
    default:
      return mode;
  }
}

function summarizeDetectedModes(modes: string[]): string {
  if (modes.length === 0) {
    return '';
  }
  const unique = Array.from(new Set(modes.map((m) => formatGrayscaleLabel(m))));
  return ` · Auto grayscale: ${unique.join(', ')}`;
}

function formatPreviewPipelineLabel(
  settings: EncoderSettings,
  usedExactBinary: boolean,
  detectedGrayscaleMode: string | null,
): string {
  const parts: string[] = [];
  if (settings.grayscaleMode === 'auto') {
    const resolved = detectedGrayscaleMode
      ? `Auto→${formatGrayscaleLabel(detectedGrayscaleMode)}`
      : 'Auto';
    parts.push(settings.invert ? `${resolved}+Inv` : resolved);
  } else if (settings.grayscaleMode !== 'bt709' || settings.invert) {
    const grayLabel = formatGrayscaleLabel(settings.grayscaleMode);
    parts.push(settings.invert ? `${grayLabel}+Inv` : grayLabel);
  }
  if (settings.dcciEnabled) {
    parts.push(
      `DCCI ${settings.dcciZoomRatio}× (T=${settings.dcciThreshold}, k=${settings.dcciExponent})`,
    );
  }
  if (usedExactBinary) {
    parts.push('Exact 2-color');
  } else if (settings.binarize === 'threshold') {
    parts.push(`Threshold (${settings.threshold})`);
  } else {
    const effWindow = settings.dcciEnabled
      ? scaledWolfWindowSize(settings.wolfWindowSize, settings.dcciZoomRatio)
      : settings.wolfWindowSize;
    parts.push(`Wolf-Jolion (w=${effWindow}, k=${settings.wolfK})`);
  }
  return parts.join(' → ');
}

async function runPreviewRender(): Promise<void> {
  const activeId = selectedPreviewId;
  const item = activeId ? queueItems.find((entry) => entry.id === activeId) : undefined;
  if (!item) {
    previewEmpty.hidden = false;
    previewContent.hidden = true;
    previewBusy.hidden = true;
    return;
  }

  if (!previewPanel.open) {
    previewNeedsRefresh = true;
    return;
  }

  previewNeedsRefresh = false;
  previewEmpty.hidden = true;
  previewContent.hidden = false;
  previewError.hidden = true;
  previewBusy.hidden = false;

  const epoch = ++previewEpoch;
  const liveSettings = readFormSettings();

  try {
    const origPromise =
      previewViewMode !== 'binarized'
        ? ensureOrigBitmap(item, epoch).catch(() => undefined)
        : Promise.resolve();

    const [result] = await Promise.all([previewClient.render(item, liveSettings), origPromise]);
    if (result === null) {
      return;
    }

    if (epoch !== previewEpoch || selectedPreviewId !== item.id) {
      result.bitmap.close();
      return;
    }

    if (previewBinBitmap !== null) {
      previewBinBitmap.close();
    }
    previewBinBitmap = result.bitmap;
    previewBinItemId = result.itemId;

    drawPreviewCanvas();

    lastPreviewDetectedGrayscale = result.detectedGrayscaleMode;
    updateAutoGrayscaleNote();

    const inkPct =
      result.totalPixels > 0
        ? ((result.foregroundPixels / result.totalPixels) * 100).toFixed(1)
        : '0.0';
    const despecklePart =
      result.despeckledPixels > 0 ? ` · ${result.despeckledPixels} px despeckled` : '';
    const pipeline = formatPreviewPipelineLabel(
      liveSettings,
      result.usedExactBinary,
      result.detectedGrayscaleMode,
    );
    previewStats.textContent = `${result.width}×${result.height} · ${pipeline} · ${inkPct}% ink${despecklePart} · ${result.elapsedMs} ms`;
  } catch (err) {
    if (epoch === previewEpoch) {
      previewError.hidden = false;
      previewError.textContent = err instanceof Error ? err.message : String(err);
    }
  } finally {
    if (epoch === previewEpoch) {
      previewBusy.hidden = true;
    }
  }
}

function schedulePreview(delayMs = 120): void {
  if (previewDebounceTimer !== null) {
    clearTimeout(previewDebounceTimer);
    previewDebounceTimer = null;
  }

  if (selectedPreviewId === null) {
    lastPreviewDetectedGrayscale = null;
    updateAutoGrayscaleNote();
    previewEmpty.hidden = false;
    previewContent.hidden = true;
    previewBusy.hidden = true;
    return;
  }

  previewEmpty.hidden = true;
  previewContent.hidden = false;

  if (!previewPanel.open) {
    previewNeedsRefresh = true;
    return;
  }

  if (delayMs <= 0) {
    void runPreviewRender();
    return;
  }

  previewDebounceTimer = setTimeout(() => {
    previewDebounceTimer = null;
    void runPreviewRender();
  }, delayMs);
}

function renderProgress(progress: WorkerProgressMessage, targetLabel = 'JBIG2 PDF/A-2b'): void {
  statusBox.hidden = false;
  const total = Math.max(1, progress.totalPages);
  let pct = Math.round(((progress.pageIndex + 0.5) / total) * 80);
  let label = `Page ${progress.pageIndex + 1}/${total}: ${progress.filename}`;
  if (progress.stage === 'decoding') {
    pct = Math.round(((progress.pageIndex + 0.25) / total) * 80);
    label = `Decoding ${progress.pageIndex + 1}/${total}: ${progress.filename}`;
  } else if (progress.stage === 'binarizing') {
    pct = Math.round(((progress.pageIndex + 0.75) / total) * 80);
    label = `Binarizing ${progress.pageIndex + 1}/${total}: ${progress.filename}`;
  } else if (progress.stage === 'encoding') {
    pct =
      targetLabel === 'Lossless WebP'
        ? Math.round(((progress.pageIndex + 0.8) / total) * 90)
        : 90;
    label =
      targetLabel === 'Lossless WebP'
        ? `Encoding WebP ${progress.pageIndex + 1}/${total}: ${progress.filename}`
        : `Encoding ${total} ${total === 1 ? 'page' : 'pages'} into ${targetLabel}...`;
  }
  statusText.textContent = label;
  statusPct.textContent = `${pct}%`;
  progressBar.style.width = `${pct}%`;
}

function triggerAnchorDownload(blobUrl: string, filename: string): void {
  const link = document.createElement('a');
  link.href = blobUrl;
  link.download = filename;
  link.rel = 'noopener';
  link.style.display = 'none';
  document.body.append(link);
  link.click();
  link.remove();
}

async function downloadBlobAndRevoke(
  blob: Blob,
  filename: string,
): Promise<ExportDownloadLink | null> {
  const android = await isAndroidPlatform();
  const downloadsApi = android
    ? null
    : (browser as unknown as { downloads?: typeof browser.downloads }).downloads;

  if (!downloadsApi || typeof downloadsApi.download !== 'function') {
    // Use application/octet-stream so Firefox for Android downloads the file
    // directly instead of opening it inline in the built-in PDF/image viewer.
    const downloadBlob = new Blob([blob], { type: 'application/octet-stream' });
    const blobUrl = URL.createObjectURL(downloadBlob);
    activeExportBlobUrls.push(blobUrl);
    triggerAnchorDownload(blobUrl, filename);
    return { blobUrl, filename };
  }

  const blobUrl = URL.createObjectURL(blob);

  try {
    const downloadId = await downloadsApi.download({
      url: blobUrl,
      filename,
      saveAs: false,
    });
    if (typeof downloadsApi.onChanged?.addListener !== 'function') {
      setTimeout(() => {
        URL.revokeObjectURL(blobUrl);
      }, 60_000);
      return null;
    }
    const listener = (delta: { id: number; state?: { current?: string } }) => {
      if (delta.id !== downloadId) return;
      const state = delta.state?.current;
      if (state === 'complete' || state === 'interrupted') {
        downloadsApi.onChanged.removeListener(listener);
        URL.revokeObjectURL(blobUrl);
      }
    };
    downloadsApi.onChanged.addListener(listener);
    setTimeout(() => {
      downloadsApi.onChanged.removeListener(listener);
      URL.revokeObjectURL(blobUrl);
    }, 60_000);
    return null;
  } catch (err) {
    URL.revokeObjectURL(blobUrl);
    throw err;
  }
}

async function handleBuildPdf(): Promise<void> {
  if (isBusy || queueItems.length === 0) return;
  isBusy = true;
  busyKind = 'pdf';
  revokeActiveExportUrls();
  errorBox.hidden = true;
  resultBox.hidden = true;
  statusBox.hidden = false;
  statusText.textContent = 'Initializing WebAssembly worker...';
  statusPct.textContent = '0%';
  progressBar.style.width = '5%';
  renderQueue();

  try {
    await persistFormSettings();
    previewClient.dispose();
    const pages = queueItems.map((item) => ({
      blob: item.blob,
      filename: item.filename,
    }));

    const result = await encodeBlobsToPdf(pages, currentSettings, (p) =>
      renderProgress(p, 'JBIG2 PDF/A-2b'),
    );
    progressBar.style.width = '100%';
    statusPct.textContent = '100%';
    statusText.textContent = 'Saving PDF/A-2b...';

    const first = queueItems[0];
    const filename =
      queueItems.length === 1 && first && currentSettings.title.trim().length === 0
        ? buildSinglePdfFilename(first.filename)
        : buildMultiPdfFilename(queueItems.length, currentSettings.title);

    const downloadLink = await downloadBlobAndRevoke(
      new Blob([result.pdfBuffer], { type: 'application/pdf' }),
      filename,
    );
    statusText.textContent = 'Done';

    const ratio =
      result.byteLength > 0 && result.rawBitmapBytes > 0
        ? `${(result.rawBitmapBytes / result.byteLength).toFixed(1)}x vs 1-bit`
        : 'compressed';
    const autoPart = summarizeDetectedModes(result.detectedGrayscaleModes);

    renderExportResult(
      `Built ${filename} (${result.pageCount} ${
        result.pageCount === 1 ? 'page' : 'pages'
      }, ${formatBytes(result.byteLength)}, ${ratio} in ${result.elapsedMs} ms${autoPart}).`,
      downloadLink ? [downloadLink] : [],
    );

    if (currentSettings.clearQueueAfterExport) {
      await clearQueue();
      await refreshQueue();
      await notifyBadgeSync();
    }
  } catch (err) {
    errorBox.hidden = false;
    errorBox.textContent = err instanceof Error ? err.message : String(err);
  } finally {
    isBusy = false;
    busyKind = null;
    renderQueue();
  }
}

async function handleSaveWebp(): Promise<void> {
  if (isBusy || queueItems.length === 0) return;
  isBusy = true;
  busyKind = 'webp';
  revokeActiveExportUrls();
  errorBox.hidden = true;
  resultBox.hidden = true;
  statusBox.hidden = false;
  statusText.textContent = 'Initializing WebAssembly worker...';
  statusPct.textContent = '0%';
  progressBar.style.width = '5%';
  renderQueue();

  try {
    await persistFormSettings();
    previewClient.dispose();
    const pages = queueItems.map((item) => ({
      blob: item.blob,
      filename: item.filename,
    }));

    const result = await encodeBlobsToWebp(pages, currentSettings, (p) =>
      renderProgress(p, 'Lossless WebP'),
    );
    progressBar.style.width = '100%';
    statusPct.textContent = '100%';
    statusText.textContent = 'Saving Lossless WebP...';

    const filenames = deduplicateWebpFilenames(result.pages.map((p) => p.filename));
    let totalBytes = 0;
    const detectedModes: string[] = [];
    const downloadLinks: ExportDownloadLink[] = [];

    for (let i = 0; i < result.pages.length; i += 1) {
      const page = result.pages[i];
      const outName = filenames[i] ?? `page-${i + 1}.webp`;
      if (!page) {
        continue;
      }
      totalBytes += page.byteLength;
      if (page.detectedGrayscaleMode) {
        detectedModes.push(page.detectedGrayscaleMode);
      }
      const link = await downloadBlobAndRevoke(
        new Blob([page.webpBuffer], { type: 'image/webp' }),
        outName,
      );
      if (link) {
        downloadLinks.push(link);
      }
    }
    statusText.textContent = 'Done';

    const modeLabel = currentSettings.webpMode === 'grayscale' ? '8-bit grayscale' : '1-bit binarized';
    const autoPart = summarizeDetectedModes(detectedModes);
    const savedLabel =
      result.pages.length === 1
        ? (filenames[0] ?? 'image.webp')
        : `${result.pages.length} .webp files`;

    renderExportResult(
      `Saved ${savedLabel} (${modeLabel}, ${formatBytes(
        totalBytes,
      )} in ${result.elapsedMs} ms${autoPart}).`,
      downloadLinks,
    );

    if (currentSettings.clearQueueAfterExport) {
      await clearQueue();
      await refreshQueue();
      await notifyBadgeSync();
    }
  } catch (err) {
    errorBox.hidden = false;
    errorBox.textContent = err instanceof Error ? err.message : String(err);
  } finally {
    isBusy = false;
    busyKind = null;
    renderQueue();
  }
}

async function setPreviewViewMode(mode: PreviewViewMode): Promise<void> {
  previewViewMode = mode;
  updatePreviewToolbarUi();
  const activeId = selectedPreviewId;
  const item = activeId ? queueItems.find((entry) => entry.id === activeId) : undefined;
  if (item && mode !== 'binarized' && (previewOrigItemId !== item.id || previewOrigBitmap === null)) {
    const epoch = previewEpoch;
    await ensureOrigBitmap(item, epoch).catch(() => undefined);
  }
  drawPreviewCanvas();
}

function updateSplitFromPointer(clientX: number): void {
  const rect = previewCanvas.getBoundingClientRect();
  if (rect.width <= 0) {
    return;
  }
  const pct = clampNumber(Math.round(((clientX - rect.left) / rect.width) * 100), 0, 100);
  previewSplitPct = pct;
  previewSplitRange.value = String(pct);
  drawPreviewCanvas();
}

async function init(): Promise<void> {
  void isAndroidPlatform();
  currentSettings = await loadSettings();
  applySettingsToForm(currentSettings);
  updatePreviewToolbarUi();
  updatePreviewPinUi();

  previewPinBtn.addEventListener('click', (event) => {
    event.preventDefault();
    event.stopPropagation();
    isPreviewPinned = !isPreviewPinned;
    previewPinUserOverride = isPreviewPinned;
    if (isPreviewPinned && !previewPanel.open) {
      previewPanel.open = true;
    }
    updatePreviewPinUi();
  });

  narrowViewportQuery.addEventListener('change', (event) => {
    if (previewPinUserOverride === null) {
      isPreviewPinned = event.matches;
      updatePreviewPinUi();
    }
  });

  browseBtn.addEventListener('click', () => fileInput.click());
  dropzone.addEventListener('click', (event) => {
    if (event.target !== browseBtn) {
      fileInput.click();
    }
  });
  dropzone.addEventListener('keydown', (event) => {
    if (event.key === 'Enter' || event.key === ' ') {
      event.preventDefault();
      fileInput.click();
    }
  });

  fileInput.addEventListener('change', () => {
    if (fileInput.files && fileInput.files.length > 0) {
      void addLocalFiles(fileInput.files);
      fileInput.value = '';
    }
  });

  dropzone.addEventListener('dragover', (event) => {
    event.preventDefault();
    dropzone.classList.add('drag-active');
  });
  dropzone.addEventListener('dragleave', () => {
    dropzone.classList.remove('drag-active');
  });
  dropzone.addEventListener('drop', (event) => {
    event.preventDefault();
    dropzone.classList.remove('drag-active');
    if (event.dataTransfer?.files && event.dataTransfer.files.length > 0) {
      void addLocalFiles(event.dataTransfer.files);
    }
  });

  openTabBtn.addEventListener('click', () => {
    void browser.tabs.create({ url: browser.runtime.getURL('/sidepanel.html') });
  });

  pickPageBtn.addEventListener('click', () => {
    errorBox.hidden = true;
    void (async () => {
      try {
        const res = (await browser.runtime.sendMessage({
          type: 'PICKER_START',
        } satisfies BackgroundRuntimeMessage)) as PickerStartResponse | undefined;
        if (res && !res.ok) {
          errorBox.hidden = false;
          errorBox.textContent = res.message;
        }
      } catch (err) {
        errorBox.hidden = false;
        errorBox.textContent = err instanceof Error ? err.message : String(err);
      }
    })();
  });

  clearBtn.addEventListener('click', () => {
    if (isBusy) return;
    void (async () => {
      await clearQueue();
      await refreshQueue();
      await notifyBadgeSync();
    })();
  });

  buildBtn.addEventListener('click', () => {
    void handleBuildPdf();
  });

  buildWebpBtn.addEventListener('click', () => {
    void handleSaveWebp();
  });

  const settingInputs = [
    optGrayscaleMode,
    optAlphaMatte,
    optInvert,
    optDcciEnabled,
    optDcciZoom,
    optDcciThreshold,
    optDcciExponent,
    optWebpMode,
    optBinarize,
    optWolfWindow,
    optWolfK,
    optThreshold,
    optMode,
    optResidual,
    optDpi,
    optDespeckleEnabled,
    optDespeckleArea,
    optInlineRefinement,
    optTpgdon,
    optClearAfter,
    optTitle,
    optAuthor,
  ];
  const binarizeInputs = new Set<HTMLElement>([
    optGrayscaleMode,
    optAlphaMatte,
    optInvert,
    optDcciEnabled,
    optDcciZoom,
    optDcciThreshold,
    optDcciExponent,
    optBinarize,
    optWolfWindow,
    optWolfK,
    optThreshold,
    optDespeckleEnabled,
    optDespeckleArea,
  ]);

  for (const input of settingInputs) {
    input.addEventListener('change', () => {
      void persistFormSettings();
      if (binarizeInputs.has(input)) {
        schedulePreview(0);
      }
    });
  }

  optBinarize.addEventListener('change', () => {
    updateControlStates();
  });

  optGrayscaleMode.addEventListener('change', () => {
    if (optGrayscaleMode.value !== 'auto') {
      lastPreviewDetectedGrayscale = null;
    }
    updateControlStates();
  });

  optDcciEnabled.addEventListener('change', () => {
    updateControlStates();
  });

  optDcciThresholdRange.addEventListener('input', () => {
    optDcciThreshold.value = optDcciThresholdRange.value;
    schedulePreview(120);
  });
  optDcciThresholdRange.addEventListener('change', () => {
    optDcciThreshold.value = optDcciThresholdRange.value;
    void persistFormSettings();
    schedulePreview(0);
  });
  optDcciThreshold.addEventListener('input', () => {
    const parsed = Number(optDcciThreshold.value);
    if (Number.isFinite(parsed)) {
      optDcciThresholdRange.value = String(clampNumber(parsed, 1.0, 2.0));
    }
    schedulePreview(120);
  });

  optDcciExponentRange.addEventListener('input', () => {
    optDcciExponent.value = optDcciExponentRange.value;
    schedulePreview(120);
  });
  optDcciExponentRange.addEventListener('change', () => {
    optDcciExponent.value = optDcciExponentRange.value;
    void persistFormSettings();
    schedulePreview(0);
  });
  optDcciExponent.addEventListener('input', () => {
    const parsed = Number(optDcciExponent.value);
    if (Number.isFinite(parsed)) {
      optDcciExponentRange.value = String(clampNumber(Math.round(parsed), 0, 10));
    }
    schedulePreview(120);
  });

  optDcciPresetCrisp.addEventListener('click', () => {
    optDcciThreshold.value = '1.15';
    optDcciThresholdRange.value = '1.15';
    optDcciExponent.value = '5';
    optDcciExponentRange.value = '5';
    void persistFormSettings();
    schedulePreview(0);
  });

  optDcciPresetNoisy.addEventListener('click', () => {
    optDcciThreshold.value = '1.3';
    optDcciThresholdRange.value = '1.3';
    optDcciExponent.value = '3';
    optDcciExponentRange.value = '3';
    void persistFormSettings();
    schedulePreview(0);
  });

  optAlphaMatte.addEventListener('input', () => {
    schedulePreview(120);
  });

  optWolfWindowRange.addEventListener('input', () => {
    optWolfWindow.value = String(sliderPosToWolfWindow(Number(optWolfWindowRange.value)));
    updateControlStates();
    schedulePreview(120);
  });
  optWolfWindowRange.addEventListener('change', () => {
    optWolfWindow.value = String(sliderPosToWolfWindow(Number(optWolfWindowRange.value)));
    void persistFormSettings();
    schedulePreview(0);
  });
  optWolfWindow.addEventListener('input', () => {
    const parsed = Number(optWolfWindow.value);
    if (Number.isFinite(parsed)) {
      optWolfWindowRange.value = String(wolfWindowToSliderPos(parsed));
    }
    updateControlStates();
    schedulePreview(120);
  });

  optWolfKRange.addEventListener('input', () => {
    optWolfK.value = optWolfKRange.value;
    schedulePreview(120);
  });
  optWolfKRange.addEventListener('change', () => {
    optWolfK.value = optWolfKRange.value;
    void persistFormSettings();
    schedulePreview(0);
  });
  optWolfK.addEventListener('input', () => {
    const parsed = Number(optWolfK.value);
    if (Number.isFinite(parsed)) {
      optWolfKRange.value = String(clampNumber(parsed, -0.5, 1.0));
    }
    schedulePreview(120);
  });

  optThresholdRange.addEventListener('input', () => {
    optThreshold.value = optThresholdRange.value;
    schedulePreview(120);
  });
  optThresholdRange.addEventListener('change', () => {
    optThreshold.value = optThresholdRange.value;
    void persistFormSettings();
    schedulePreview(0);
  });
  optThreshold.addEventListener('input', () => {
    const parsed = Number(optThreshold.value);
    if (Number.isFinite(parsed)) {
      optThresholdRange.value = String(clampNumber(Math.round(parsed), 0, 255));
    }
    schedulePreview(120);
  });

  optDespeckleArea.addEventListener('input', () => {
    if (optDespeckleEnabled.checked) {
      schedulePreview(120);
    }
  });

  optWolfReset.addEventListener('click', () => {
    optWolfWindow.value = String(DEFAULT_ENCODER_SETTINGS.wolfWindowSize);
    optWolfWindowRange.value = String(wolfWindowToSliderPos(DEFAULT_ENCODER_SETTINGS.wolfWindowSize));
    optWolfK.value = String(DEFAULT_ENCODER_SETTINGS.wolfK);
    optWolfKRange.value = String(clampNumber(DEFAULT_ENCODER_SETTINGS.wolfK, -0.5, 1.0));
    void persistFormSettings();
    schedulePreview(0);
  });

  previewPageSelect.addEventListener('change', () => {
    if (previewPageSelect.value) {
      selectPreviewItem(previewPageSelect.value);
    }
  });

  previewViewBin.addEventListener('click', () => {
    void setPreviewViewMode('binarized');
  });
  previewViewSplit.addEventListener('click', () => {
    void setPreviewViewMode('split');
  });
  previewViewOrig.addEventListener('click', () => {
    void setPreviewViewMode('original');
  });

  previewZoomBtn.addEventListener('click', () => {
    previewZoom1x = !previewZoom1x;
    updatePreviewToolbarUi();
    drawPreviewCanvas();
  });

  previewSplitRange.addEventListener('input', () => {
    previewSplitPct = clampNumber(Number(previewSplitRange.value), 0, 100);
    drawPreviewCanvas();
  });

  let isDraggingSplit = false;
  previewCanvas.addEventListener('pointerdown', (event) => {
    if (previewViewMode !== 'split') {
      return;
    }
    isDraggingSplit = true;
    previewCanvas.setPointerCapture(event.pointerId);
    updateSplitFromPointer(event.clientX);
  });
  previewCanvas.addEventListener('pointermove', (event) => {
    if (!isDraggingSplit || previewViewMode !== 'split') {
      return;
    }
    updateSplitFromPointer(event.clientX);
  });
  previewCanvas.addEventListener('pointerup', (event) => {
    if (isDraggingSplit && previewCanvas.hasPointerCapture(event.pointerId)) {
      previewCanvas.releasePointerCapture(event.pointerId);
    }
    isDraggingSplit = false;
  });
  previewCanvas.addEventListener('pointercancel', () => {
    isDraggingSplit = false;
  });

  previewPanel.addEventListener('toggle', () => {
    if (previewPanel.open && previewNeedsRefresh) {
      schedulePreview(0);
    }
  });

  browser.runtime.onMessage.addListener((message: unknown) => {
    if (!message || typeof message !== 'object') return;
    const msg = message as Partial<BackgroundRuntimeMessage>;
    if (msg.type === 'QUEUE_UPDATED') {
      void refreshQueue();
    }
  });

  window.addEventListener('pagehide', cleanupUiResources);
  window.addEventListener('beforeunload', cleanupUiResources);

  await refreshQueue();

  // Hide "Open in Tab" if this UI is already running inside a normal browser tab.
  try {
    const tab = await browser.tabs.getCurrent();
    if (tab?.id !== undefined) {
      openTabBtn.hidden = true;
    }
  } catch {
    // Side panels do not have a current tab.
  }
}

void init();
