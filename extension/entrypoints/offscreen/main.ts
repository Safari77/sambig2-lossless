import { getTransientJob, listQueue } from '../../lib/db';
import {
  EncodeWorkerError,
  encodeBlobsToPdf,
  encodeBlobsToWebp,
} from '../../lib/encode-client';
import type {
  OffscreenEncodeResponse,
  OffscreenEncodeWebpResponse,
  OffscreenRequest,
} from '../../lib/types';

async function handleOffscreenRequest(
  msg: OffscreenRequest,
): Promise<OffscreenEncodeResponse | OffscreenEncodeWebpResponse | { ok: true }> {
  if (msg.type === 'OFFSCREEN_REVOKE_URL') {
    URL.revokeObjectURL(msg.blobUrl);
    return { ok: true };
  }

  try {
    const pages =
      msg.source === 'queue'
        ? (await listQueue()).map((item) => ({ blob: item.blob, filename: item.filename }))
        : (await getTransientJob(msg.jobId))?.items ?? [];

    if (pages.length === 0) {
      return {
        ok: false,
        code: 'EMPTY_SESSION',
        message: 'No images found for encoding.',
      };
    }

    if (msg.type === 'OFFSCREEN_ENCODE_WEBP_JOB') {
      const result = await encodeBlobsToWebp(pages, msg.settings);
      const links = result.pages.map((page) => {
        const blob = new Blob([page.webpBuffer], { type: 'image/webp' });
        const blobUrl = URL.createObjectURL(blob);
        return {
          filename: page.filename,
          blobUrl,
          byteLength: page.byteLength,
          width: page.width,
          height: page.height,
          rawBytes: page.rawBytes,
          detectedGrayscaleMode: page.detectedGrayscaleMode,
        };
      });
      return {
        ok: true,
        pages: links,
        elapsedMs: result.elapsedMs,
      };
    }

    const result = await encodeBlobsToPdf(pages, msg.settings);
    const pdfBlob = new Blob([result.pdfBuffer], { type: 'application/pdf' });
    const blobUrl = URL.createObjectURL(pdfBlob);

    return {
      ok: true,
      blobUrl,
      byteLength: result.byteLength,
      pageCount: result.pageCount,
      rawBitmapBytes: result.rawBitmapBytes,
      elapsedMs: result.elapsedMs,
    };
  } catch (err) {
    const code = err instanceof EncodeWorkerError ? err.code : 'OFFSCREEN_ENCODE_FAILED';
    const message = err instanceof Error ? err.message : String(err);
    return { ok: false, code, message };
  }
}

interface ChromeRuntimeCompat {
  onMessage: {
    addListener(
      listener: (
        message: unknown,
        sender: unknown,
        sendResponse: (response: unknown) => void,
      ) => boolean | void,
    ): void;
  };
}

const chromeRuntime = (globalThis as unknown as { chrome: { runtime: ChromeRuntimeCompat } }).chrome
  .runtime;

chromeRuntime.onMessage.addListener((message, _sender, sendResponse) => {
  if (!message || typeof message !== 'object') {
    return false;
  }
  const candidate = message as Partial<OffscreenRequest>;
  if (candidate.target !== 'offscreen') {
    return false;
  }

  void handleOffscreenRequest(candidate as OffscreenRequest)
    .then(sendResponse)
    .catch((err) => {
      sendResponse({
        ok: false,
        code: 'OFFSCREEN_ERROR',
        message: err instanceof Error ? err.message : String(err),
      } satisfies OffscreenEncodeResponse);
    });

  return true;
});
