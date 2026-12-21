import { browser } from 'wxt/browser';
import { deriveImageFilename } from '../lib/filename';
import type { BackgroundRuntimeMessage, PickedImagePayload } from '../lib/types';

const PICKER_HOST_ID = 'sambig2-image-picker-host';

interface PickerWindowState {
  cleanup?: () => void;
}

async function blobUrlToDataUrl(blobUrl: string, img: HTMLImageElement): Promise<string> {
  try {
    const response = await fetch(blobUrl);
    const blob = await response.blob();
    return await new Promise<string>((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => {
        if (typeof reader.result === 'string') {
          resolve(reader.result);
        } else {
          reject(new Error('FileReader did not produce a string'));
        }
      };
      reader.onerror = () => reject(reader.error ?? new Error('FileReader failed'));
      reader.readAsDataURL(blob);
    });
  } catch {
    const w = img.naturalWidth || img.width;
    const h = img.naturalHeight || img.height;
    const canvas = document.createElement('canvas');
    canvas.width = w;
    canvas.height = h;
    const ctx = canvas.getContext('2d');
    if (!ctx) {
      throw new Error('Failed to copy blob image in page context');
    }
    ctx.fillStyle = '#ffffff';
    ctx.fillRect(0, 0, w, h);
    ctx.drawImage(img, 0, 0);
    return canvas.toDataURL('image/png');
  }
}

export default defineUnlistedScript(() => {
  const win = window as unknown as { __sambig2PickerState?: PickerWindowState };
  if (win.__sambig2PickerState?.cleanup) {
    win.__sambig2PickerState.cleanup();
    return;
  }

  const host = document.createElement('div');
  host.id = PICKER_HOST_ID;
  host.style.all = 'initial';
  host.style.position = 'fixed';
  host.style.inset = '0';
  host.style.zIndex = '2147483647';
  host.style.pointerEvents = 'none';

  const shadow = host.attachShadow({ mode: 'open' });
  const style = document.createElement('style');
  style.textContent = `
    :host {
      font-family: system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
    }
    .overlay-layer {
      position: fixed;
      inset: 0;
      pointer-events: none;
    }
    .hover-ring {
      position: fixed;
      border: 2px dashed #2563eb;
      background: rgba(37, 99, 235, 0.08);
      border-radius: 4px;
      pointer-events: none;
      display: none;
      box-sizing: border-box;
    }
    .sel-box {
      position: fixed;
      border: 3px solid #16a34a;
      background: rgba(22, 163, 74, 0.12);
      border-radius: 4px;
      pointer-events: none;
      box-sizing: border-box;
    }
    .sel-badge {
      position: absolute;
      top: 6px;
      left: 6px;
      min-width: 24px;
      height: 24px;
      padding: 0 7px;
      border-radius: 999px;
      background: #16a34a;
      color: #ffffff;
      font-size: 12px;
      font-weight: 700;
      line-height: 24px;
      text-align: center;
      box-shadow: 0 2px 6px rgba(0,0,0,0.35);
    }
    .toolbar {
      position: fixed;
      bottom: 20px;
      left: 50%;
      transform: translateX(-50%);
      display: flex;
      flex-wrap: wrap;
      align-items: center;
      justify-content: center;
      gap: 10px;
      max-width: calc(100vw - 16px);
      box-sizing: border-box;
      padding: 10px 14px;
      border-radius: 12px;
      background: #0f172a;
      color: #f8fafc;
      border: 1px solid rgba(255,255,255,0.18);
      box-shadow: 0 12px 32px rgba(0,0,0,0.4);
      pointer-events: auto;
      font-size: 13px;
    }
    .title {
      font-weight: 600;
      margin-right: 4px;
      white-space: nowrap;
    }
    .btn {
      border: 0;
      border-radius: 8px;
      padding: 7px 12px;
      font-size: 12px;
      font-weight: 600;
      cursor: pointer;
      white-space: nowrap;
    }
    .btn:disabled {
      opacity: 0.45;
      cursor: not-allowed;
    }
    .btn-primary {
      background: #2563eb;
      color: #ffffff;
    }
    .btn-success {
      background: #16a34a;
      color: #ffffff;
    }
    .btn-ghost {
      background: rgba(255,255,255,0.14);
      color: #f8fafc;
    }
  `;

  const overlayLayer = document.createElement('div');
  overlayLayer.className = 'overlay-layer';

  const hoverRing = document.createElement('div');
  hoverRing.className = 'hover-ring';
  overlayLayer.appendChild(hoverRing);

  const badgesLayer = document.createElement('div');
  overlayLayer.appendChild(badgesLayer);

  const toolbar = document.createElement('div');
  toolbar.className = 'toolbar';

  const titleEl = document.createElement('span');
  titleEl.className = 'title';
  titleEl.textContent = 'Click images to select (0)';

  const addQueueBtn = document.createElement('button');
  addQueueBtn.className = 'btn btn-primary';
  addQueueBtn.textContent = 'Add 0 to Queue';
  addQueueBtn.disabled = true;

  const buildBtn = document.createElement('button');
  buildBtn.className = 'btn btn-success';
  buildBtn.textContent = 'Build PDF Now';
  buildBtn.disabled = true;

  const cancelBtn = document.createElement('button');
  cancelBtn.className = 'btn btn-ghost';
  cancelBtn.textContent = 'Cancel (Esc)';

  toolbar.append(titleEl, addQueueBtn, buildBtn, cancelBtn);
  shadow.append(style, overlayLayer, toolbar);
  (document.documentElement || document.body).appendChild(host);

  const selected: HTMLImageElement[] = [];
  let hoveredImg: HTMLImageElement | null = null;

  function renderOverlays(): void {
    // Prune detached images if DOM mutated.
    for (let i = selected.length - 1; i >= 0; i -= 1) {
      const img = selected[i];
      if (!img || !img.isConnected) {
        selected.splice(i, 1);
      }
    }

    badgesLayer.replaceChildren();
    selected.forEach((img, index) => {
      const rect = img.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) return;
      const box = document.createElement('div');
      box.className = 'sel-box';
      box.style.left = `${rect.left}px`;
      box.style.top = `${rect.top}px`;
      box.style.width = `${rect.width}px`;
      box.style.height = `${rect.height}px`;

      const badge = document.createElement('span');
      badge.className = 'sel-badge';
      badge.textContent = String(index + 1);
      box.appendChild(badge);
      badgesLayer.appendChild(box);
    });

    if (hoveredImg && hoveredImg.isConnected && !selected.includes(hoveredImg)) {
      const rect = hoveredImg.getBoundingClientRect();
      if (rect.width > 0 && rect.height > 0) {
        hoverRing.style.display = 'block';
        hoverRing.style.left = `${rect.left}px`;
        hoverRing.style.top = `${rect.top}px`;
        hoverRing.style.width = `${rect.width}px`;
        hoverRing.style.height = `${rect.height}px`;
      } else {
        hoverRing.style.display = 'none';
      }
    } else {
      hoverRing.style.display = 'none';
    }

    const count = selected.length;
    titleEl.textContent = `Click images to select (${count})`;
    addQueueBtn.textContent = `Add ${count} to Queue`;
    addQueueBtn.disabled = count === 0;
    buildBtn.disabled = count === 0;
  }

  function findImageAtPoint(clientX: number, clientY: number): HTMLImageElement | null {
    const stack = document.elementsFromPoint(clientX, clientY);
    for (const el of stack) {
      if (el instanceof HTMLImageElement && (el.currentSrc || el.src)) {
        return el;
      }
    }
    return null;
  }

  const onMouseMove = (event: MouseEvent) => {
    const path = event.composedPath();
    if (path.includes(toolbar)) {
      hoveredImg = null;
      renderOverlays();
      return;
    }
    hoveredImg = findImageAtPoint(event.clientX, event.clientY);
    renderOverlays();
  };

  const onClick = (event: MouseEvent) => {
    const path = event.composedPath();
    if (path.includes(toolbar)) {
      return;
    }
    const img = findImageAtPoint(event.clientX, event.clientY);
    if (!img) {
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    event.stopImmediatePropagation();

    const idx = selected.indexOf(img);
    if (idx >= 0) {
      selected.splice(idx, 1);
    } else {
      selected.push(img);
    }
    renderOverlays();
  };

  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key === 'Escape') {
      event.preventDefault();
      cleanup();
    }
  };

  const onScrollOrResize = () => {
    renderOverlays();
  };

  async function submit(action: 'queue' | 'build'): Promise<void> {
    if (selected.length === 0) return;
    addQueueBtn.disabled = true;
    buildBtn.disabled = true;
    titleEl.textContent = 'Preparing selected images...';

    const items: PickedImagePayload[] = [];
    for (const [idx, img] of selected.entries()) {
      const src = img.currentSrc || img.src;
      if (!src) continue;
      const fallback = img.alt?.trim() || `picked-${idx + 1}`;
      const filename = deriveImageFilename(src, undefined, src.startsWith('blob:') ? `${fallback}.png` : undefined);
      if (src.startsWith('blob:')) {
        const dataUrl = await blobUrlToDataUrl(src, img);
        items.push({ url: src, filename, dataUrl });
      } else {
        items.push({ url: src, filename });
      }
    }

    await browser.runtime.sendMessage({
      type: 'PICKER_SUBMIT',
      action,
      items,
    } satisfies BackgroundRuntimeMessage);

    cleanup();
  }

  addQueueBtn.addEventListener('click', () => {
    void submit('queue');
  });
  buildBtn.addEventListener('click', () => {
    void submit('build');
  });
  cancelBtn.addEventListener('click', () => {
    cleanup();
  });

  document.addEventListener('mousemove', onMouseMove, true);
  document.addEventListener('click', onClick, true);
  document.addEventListener('keydown', onKeyDown, true);
  window.addEventListener('scroll', onScrollOrResize, true);
  window.addEventListener('resize', onScrollOrResize, true);

  function cleanup(): void {
    document.removeEventListener('mousemove', onMouseMove, true);
    document.removeEventListener('click', onClick, true);
    document.removeEventListener('keydown', onKeyDown, true);
    window.removeEventListener('scroll', onScrollOrResize, true);
    window.removeEventListener('resize', onScrollOrResize, true);
    host.remove();
    delete win.__sambig2PickerState;
  }

  win.__sambig2PickerState = { cleanup };
  renderOverlays();
});
