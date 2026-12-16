import type {
  EncodeInputPage,
  EncoderSettings,
  WorkerDoneMessage,
  WorkerOutMessage,
  WorkerProgressMessage,
} from './types';
import { toWasmOptionsJson } from './types';

export interface EncodePdfResult {
  pdfBuffer: ArrayBuffer;
  byteLength: number;
  pageCount: number;
  rawBitmapBytes: number;
  elapsedMs: number;
}

export class EncodeWorkerError extends Error {
  readonly code: string;

  constructor(code: string, message: string) {
    super(message);
    this.name = 'EncodeWorkerError';
    this.code = code;
  }
}

/**
 * Encodes one or more image Blobs into a lossless JBIG2 PDF/A-2b document inside
 * a Dedicated Module Web Worker loaded from a static extension asset URL.
 */
export function encodeBlobsToPdf(
  pages: EncodeInputPage[],
  settings: EncoderSettings,
  onProgress?: (progress: WorkerProgressMessage) => void,
): Promise<EncodePdfResult> {
  if (pages.length === 0) {
    return Promise.reject(new EncodeWorkerError('EMPTY_SESSION', 'No pages provided to encode.'));
  }

  const jobId = crypto.randomUUID();
  const optionsJson = toWasmOptionsJson(settings);

  const worker = new Worker(new URL('./jbig2.worker.ts', import.meta.url), {
    type: 'module',
  });

  return new Promise<EncodePdfResult>((resolve, reject) => {
    let settled = false;

    const cleanup = () => {
      worker.terminate();
    };

    worker.onmessage = (event: MessageEvent<WorkerOutMessage>) => {
      const msg = event.data;
      if (!msg || !('jobId' in msg) || msg.jobId !== jobId) {
        return;
      }

      if (msg.type === 'PROGRESS') {
        onProgress?.(msg);
        return;
      }

      if (msg.type === 'DONE') {
        settled = true;
        cleanup();
        const done = msg as WorkerDoneMessage;
        resolve({
          pdfBuffer: done.pdfBuffer,
          byteLength: done.byteLength,
          pageCount: done.pageCount,
          rawBitmapBytes: done.rawBitmapBytes,
          elapsedMs: done.elapsedMs,
        });
        return;
      }

      if (msg.type === 'ERROR') {
        settled = true;
        cleanup();
        reject(new EncodeWorkerError(msg.code, msg.message));
      }
    };

    worker.onerror = (event: ErrorEvent) => {
      if (settled) {
        return;
      }
      settled = true;
      cleanup();
      reject(
        new EncodeWorkerError(
          'WORKER_ERROR',
          event.message || 'Web Worker terminated unexpectedly during JBIG2 encoding.',
        ),
      );
    };

    worker.postMessage({
      type: 'ENCODE_PAGES',
      jobId,
      pages,
      optionsJson,
    });
  });
}
