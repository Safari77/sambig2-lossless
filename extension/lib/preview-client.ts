import { EncodeWorkerError } from './encode-client';
import type {
  EncoderSettings,
  QueueItem,
  WorkerInMessage,
  WorkerOutMessage,
  WorkerPreviewRequest,
} from './types';
import { toWasmOptionsJson } from './types';

export interface PreviewRenderResult {
  itemId: string;
  bitmap: ImageBitmap;
  width: number;
  height: number;
  foregroundPixels: number;
  totalPixels: number;
  usedExactBinary: boolean;
  despeckledPixels: number;
  detectedGrayscaleMode: string | null;
  elapsedMs: number;
}

interface PendingPreview {
  item: QueueItem;
  optionsJson: string;
  requestId: number;
  sentWithBlob: boolean;
  superseded: boolean;
  resolve: (result: PreviewRenderResult | null) => void;
  reject: (err: Error) => void;
}

interface QueuedPreview {
  item: QueueItem;
  optionsJson: string;
  resolve: (result: PreviewRenderResult | null) => void;
  reject: (err: Error) => void;
}

/**
 * Manages a lazy persistent Web Worker for full-resolution binarization previews
 * with 1-in-flight + 1-queued-latest request coalescing and decoded luma caching.
 */
export class PreviewClient {
  private worker: Worker | null = null;
  private cachedItemId: string | null = null;
  private nextRequestId = 1;
  private inFlight: PendingPreview | null = null;
  private queued: QueuedPreview | null = null;

  render(item: QueueItem, settings: EncoderSettings): Promise<PreviewRenderResult | null> {
    const optionsJson = toWasmOptionsJson(settings);

    if (this.queued !== null) {
      this.queued.resolve(null);
      this.queued = null;
    }

    return new Promise<PreviewRenderResult | null>((resolve, reject) => {
      if (this.inFlight !== null) {
        this.inFlight.superseded = true;
        this.queued = { item, optionsJson, resolve, reject };
        return;
      }

      this.dispatch(item, optionsJson, resolve, reject);
    });
  }

  clearCache(): void {
    this.cachedItemId = null;
    if (this.inFlight !== null) {
      this.inFlight.superseded = true;
    }
    if (this.queued !== null) {
      this.queued.resolve(null);
      this.queued = null;
    }
    if (this.worker !== null) {
      const clearMsg: WorkerInMessage = { type: 'PREVIEW_CLEAR' };
      this.worker.postMessage(clearMsg);
    }
  }

  dispose(): void {
    if (this.queued !== null) {
      this.queued.resolve(null);
      this.queued = null;
    }
    if (this.inFlight !== null) {
      this.inFlight.superseded = true;
      this.inFlight.resolve(null);
      this.inFlight = null;
    }
    this.cachedItemId = null;
    if (this.worker !== null) {
      this.worker.terminate();
      this.worker = null;
    }
  }

  private ensureWorker(): Worker {
    if (this.worker !== null) {
      return this.worker;
    }

    const worker = new Worker(new URL('./jbig2.worker.ts', import.meta.url), {
      type: 'module',
    });

    worker.onmessage = (event: MessageEvent<WorkerOutMessage>) => {
      const msg = event.data;
      if (!msg || (msg.type !== 'PREVIEW_DONE' && msg.type !== 'PREVIEW_ERROR')) {
        return;
      }

      const active = this.inFlight;
      if (active === null || msg.requestId !== active.requestId) {
        if (msg.type === 'PREVIEW_DONE') {
          msg.bitmap.close();
        }
        return;
      }

      if (msg.type === 'PREVIEW_ERROR' && msg.code === 'PREVIEW_CACHE_MISS' && !active.sentWithBlob) {
        this.cachedItemId = null;
        if (active.superseded) {
          this.inFlight = null;
          active.resolve(null);
          this.flushQueue();
          return;
        }
        const retryId = this.nextRequestId;
        this.nextRequestId += 1;
        active.requestId = retryId;
        active.sentWithBlob = true;
        const retryReq: WorkerPreviewRequest = {
          type: 'PREVIEW_PAGE',
          requestId: retryId,
          itemId: active.item.id,
          blob: active.item.blob,
          optionsJson: active.optionsJson,
        };
        worker.postMessage(retryReq);
        return;
      }

      this.inFlight = null;

      if (msg.type === 'PREVIEW_DONE') {
        if (active.superseded || this.queued !== null) {
          msg.bitmap.close();
          active.resolve(null);
        } else {
          this.cachedItemId = msg.itemId;
          active.resolve({
            itemId: msg.itemId,
            bitmap: msg.bitmap,
            width: msg.width,
            height: msg.height,
            foregroundPixels: msg.foregroundPixels,
            totalPixels: msg.width * msg.height,
            usedExactBinary: msg.usedExactBinary,
            despeckledPixels: msg.despeckledPixels,
            detectedGrayscaleMode: msg.detectedGrayscaleMode,
            elapsedMs: msg.elapsedMs,
          });
        }
      } else {
        if (active.superseded) {
          active.resolve(null);
        } else {
          active.reject(new EncodeWorkerError(msg.code, msg.message));
        }
      }

      this.flushQueue();
    };

    worker.onerror = (event: ErrorEvent) => {
      const active = this.inFlight;
      this.inFlight = null;
      this.cachedItemId = null;
      if (this.worker === worker) {
        worker.terminate();
        this.worker = null;
      }

      if (active !== null) {
        if (active.superseded) {
          active.resolve(null);
        } else {
          active.reject(
            new EncodeWorkerError(
              'WORKER_ERROR',
              event.message || 'Web Worker terminated unexpectedly during preview rendering.',
            ),
          );
        }
      }

      this.flushQueue();
    };

    this.worker = worker;
    return worker;
  }

  private dispatch(
    item: QueueItem,
    optionsJson: string,
    resolve: (result: PreviewRenderResult | null) => void,
    reject: (err: Error) => void,
  ): void {
    const worker = this.ensureWorker();
    const requestId = this.nextRequestId;
    this.nextRequestId += 1;
    const sendBlob = this.cachedItemId !== item.id;

    this.inFlight = {
      item,
      optionsJson,
      requestId,
      sentWithBlob: sendBlob,
      superseded: false,
      resolve,
      reject,
    };

    const req: WorkerPreviewRequest = sendBlob
      ? {
          type: 'PREVIEW_PAGE',
          requestId,
          itemId: item.id,
          blob: item.blob,
          optionsJson,
        }
      : {
          type: 'PREVIEW_PAGE',
          requestId,
          itemId: item.id,
          optionsJson,
        };

    worker.postMessage(req);
  }

  private flushQueue(): void {
    if (this.inFlight !== null || this.queued === null) {
      return;
    }
    const next = this.queued;
    this.queued = null;
    this.dispatch(next.item, next.optionsJson, next.resolve, next.reject);
  }
}
