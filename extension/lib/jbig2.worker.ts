import init, {
  PdfSession,
  encode_lossless_webp,
  preview_binarize,
  type PreviewBitmap,
  type WebpResult,
} from '../src/wasm/sambig2_pdf_wasm.js';
import wasmUrl from '../src/wasm/sambig2_pdf_wasm_bg.wasm?url';
import { decodeImageToPixels } from './decode';
import type {
  WorkerEncodeRequest,
  WorkerEncodeWebpRequest,
  WorkerInMessage,
  WorkerOutMessage,
  WorkerPreviewRequest,
  WorkerWebpPageItem,
} from './types';

const workerScope = self as unknown as {
  location: { origin: string };
  onmessage: ((event: MessageEvent<WorkerInMessage>) => void) | null;
  postMessage(message: WorkerOutMessage, transfer?: Transferable[]): void;
};

let wasmReady: Promise<unknown> | null = null;
let cachedPreview: { itemId: string; rgba: Uint8Array; width: number; height: number } | null = null;

const IS_LITTLE_ENDIAN = new Uint8Array(new Uint32Array([0x04030201]).buffer)[0] === 0x01;
// ImageData bytes are [R, G, B, A]; pack matching 32-bit values per host endianness.
const BLACK_U32 = IS_LITTLE_ENDIAN ? 0xff000000 : 0x000000ff;
const WHITE_U32 = 0xffffffff;

async function ensureWasm(): Promise<void> {
  if (wasmReady === null) {
    const resolvedUrl = new URL(wasmUrl, workerScope.location.origin).href;
    wasmReady = init({ module_or_path: resolvedUrl }).catch((err) => {
      wasmReady = null;
      throw err;
    });
  }
  await wasmReady;
}

function postMessageTyped(msg: WorkerOutMessage, transfer?: Transferable[]): void {
  if (transfer && transfer.length > 0) {
    workerScope.postMessage(msg, transfer);
  } else {
    workerScope.postMessage(msg);
  }
}

function extractErrorDetails(err: unknown): { code: string; message: string } {
  if (err && typeof err === 'object') {
    const maybeCode = (err as { code?: unknown }).code;
    const maybeMsg = (err as { message?: unknown }).message;
    return {
      code: typeof maybeCode === 'string' ? maybeCode : 'ENCODE_ERROR',
      message: typeof maybeMsg === 'string' ? maybeMsg : String(err),
    };
  }
  return { code: 'ENCODE_ERROR', message: String(err) };
}

function packedBitsToImageData(
  packed: Uint8Array,
  width: number,
  height: number,
  stride: number,
): ImageData {
  const rgba = new Uint8ClampedArray(width * height * 4);
  const u32 = new Uint32Array(rgba.buffer);
  const fullBytes = width >> 3;
  const tailBits = width & 7;

  for (let y = 0; y < height; y += 1) {
    const rowSrc = y * stride;
    let dst = y * width;

    for (let bx = 0; bx < fullBytes; bx += 1) {
      const b = packed[rowSrc + bx] ?? 0;
      if (b === 0) {
        u32.fill(WHITE_U32, dst, dst + 8);
      } else if (b === 0xff) {
        u32.fill(BLACK_U32, dst, dst + 8);
      } else {
        u32[dst] = b & 0x80 ? BLACK_U32 : WHITE_U32;
        u32[dst + 1] = b & 0x40 ? BLACK_U32 : WHITE_U32;
        u32[dst + 2] = b & 0x20 ? BLACK_U32 : WHITE_U32;
        u32[dst + 3] = b & 0x10 ? BLACK_U32 : WHITE_U32;
        u32[dst + 4] = b & 0x08 ? BLACK_U32 : WHITE_U32;
        u32[dst + 5] = b & 0x04 ? BLACK_U32 : WHITE_U32;
        u32[dst + 6] = b & 0x02 ? BLACK_U32 : WHITE_U32;
        u32[dst + 7] = b & 0x01 ? BLACK_U32 : WHITE_U32;
      }
      dst += 8;
    }

    if (tailBits > 0) {
      const b = packed[rowSrc + fullBytes] ?? 0;
      for (let bit = 0; bit < tailBits; bit += 1) {
        u32[dst + bit] = b & (0x80 >> bit) ? BLACK_U32 : WHITE_U32;
      }
    }
  }

  return new ImageData(rgba, width, height);
}

async function handleEncodePages(req: WorkerEncodeRequest): Promise<void> {
  const startMs = performance.now();
  let session: PdfSession | null = null;

  try {
    await ensureWasm();
    session = new PdfSession(req.optionsJson);
    const totalPages = req.pages.length;
    const detectedGrayscaleModes: string[] = [];

    for (let i = 0; i < totalPages; i += 1) {
      const page = req.pages[i];
      if (!page) {
        continue;
      }

      postMessageTyped({
        type: 'PROGRESS',
        jobId: req.jobId,
        stage: 'decoding',
        pageIndex: i,
        totalPages,
        filename: page.filename,
      });

      const { rgba, width, height } = await decodeImageToPixels(page.blob);

      postMessageTyped({
        type: 'PROGRESS',
        jobId: req.jobId,
        stage: 'binarizing',
        pageIndex: i,
        totalPages,
        filename: page.filename,
      });

      session.add_page(rgba, width, height);
      const detected = session.last_detected_grayscale_mode;
      if (detected) {
        detectedGrayscaleModes.push(detected);
      }
    }

    const pageCount = session.page_count;
    const rawBitmapBytes = session.raw_bitmap_bytes;

    postMessageTyped({
      type: 'PROGRESS',
      jobId: req.jobId,
      stage: 'encoding',
      pageIndex: Math.max(0, totalPages - 1),
      totalPages,
      filename: req.pages[totalPages - 1]?.filename ?? 'document.pdf',
    });

    const pdfBytes = session.finish();
    session = null;

    const pdfBuffer =
      pdfBytes.byteOffset === 0 && pdfBytes.byteLength === pdfBytes.buffer.byteLength
        ? (pdfBytes.buffer as ArrayBuffer)
        : (pdfBytes.slice().buffer as ArrayBuffer);

    postMessageTyped(
      {
        type: 'DONE',
        jobId: req.jobId,
        pdfBuffer,
        byteLength: pdfBuffer.byteLength,
        pageCount,
        rawBitmapBytes,
        detectedGrayscaleModes,
        elapsedMs: Math.round(performance.now() - startMs),
      },
      [pdfBuffer],
    );
  } catch (err) {
    if (session !== null) {
      try {
        session.free();
      } catch {
        // Ignore cleanup errors when unwinding after failure.
      }
    }
    const { code, message } = extractErrorDetails(err);
    postMessageTyped({
      type: 'ERROR',
      jobId: req.jobId,
      code,
      message,
    });
  }
}

async function handleEncodeWebpPages(req: WorkerEncodeWebpRequest): Promise<void> {
  const startMs = performance.now();
  let activeResult: WebpResult | null = null;

  try {
    await ensureWasm();
    const totalPages = req.pages.length;
    const encodedPages: WorkerWebpPageItem[] = [];
    const transfers: Transferable[] = [];

    for (let i = 0; i < totalPages; i += 1) {
      const page = req.pages[i];
      if (!page) {
        continue;
      }

      postMessageTyped({
        type: 'PROGRESS',
        jobId: req.jobId,
        stage: 'decoding',
        pageIndex: i,
        totalPages,
        filename: page.filename,
      });

      const { rgba, width, height } = await decodeImageToPixels(page.blob);

      postMessageTyped({
        type: 'PROGRESS',
        jobId: req.jobId,
        stage: 'encoding',
        pageIndex: i,
        totalPages,
        filename: page.filename,
      });

      activeResult = encode_lossless_webp(rgba, width, height, req.optionsJson);
      const outWidth = activeResult.width;
      const outHeight = activeResult.height;
      const rawBytes = activeResult.raw_bytes;
      const detectedGrayscaleMode = activeResult.detected_grayscale_mode ?? null;

      const owned = activeResult;
      activeResult = null;
      const webpBytes = owned.into_bytes();

      const webpBuffer =
        webpBytes.byteOffset === 0 && webpBytes.byteLength === webpBytes.buffer.byteLength
          ? (webpBytes.buffer as ArrayBuffer)
          : (webpBytes.slice().buffer as ArrayBuffer);

      transfers.push(webpBuffer);
      encodedPages.push({
        filename: page.filename,
        webpBuffer,
        byteLength: webpBuffer.byteLength,
        width: outWidth,
        height: outHeight,
        rawBytes,
        detectedGrayscaleMode,
      });
    }

    postMessageTyped(
      {
        type: 'WEBP_DONE',
        jobId: req.jobId,
        pages: encodedPages,
        elapsedMs: Math.round(performance.now() - startMs),
      },
      transfers,
    );
  } catch (err) {
    if (activeResult !== null) {
      try {
        activeResult.free();
      } catch {
        // Ignore cleanup errors when unwinding after failure.
      }
    }
    const { code, message } = extractErrorDetails(err);
    postMessageTyped({
      type: 'ERROR',
      jobId: req.jobId,
      code,
      message,
    });
  }
}

async function handlePreviewPage(req: WorkerPreviewRequest): Promise<void> {
  const startMs = performance.now();
  let preview: PreviewBitmap | null = null;
  let bitmap: ImageBitmap | null = null;

  try {
    await ensureWasm();

    if (cachedPreview === null || cachedPreview.itemId !== req.itemId) {
      if (!req.blob) {
        postMessageTyped({
          type: 'PREVIEW_ERROR',
          requestId: req.requestId,
          code: 'PREVIEW_CACHE_MISS',
          message: 'Preview luma cache miss; image Blob required.',
        });
        return;
      }
      const decoded = await decodeImageToPixels(req.blob);
      cachedPreview = {
        itemId: req.itemId,
        rgba: decoded.rgba,
        width: decoded.width,
        height: decoded.height,
      };
    }

    preview = preview_binarize(
      cachedPreview.rgba,
      cachedPreview.width,
      cachedPreview.height,
      req.optionsJson,
    );

    const width = preview.width;
    const height = preview.height;
    const stride = preview.stride;
    const foregroundPixels = preview.foreground_pixels;
    const usedExactBinary = preview.used_exact_binary;
    const despeckledPixels = preview.despeckled_pixels;
    const detectedGrayscaleMode = preview.detected_grayscale_mode ?? null;

    const ownedPreview = preview;
    preview = null;
    const packed = ownedPreview.into_packed_bits();

    const imageData = packedBitsToImageData(packed, width, height, stride);
    bitmap = await createImageBitmap(imageData);

    const transferable = bitmap;
    bitmap = null;
    postMessageTyped(
      {
        type: 'PREVIEW_DONE',
        requestId: req.requestId,
        itemId: req.itemId,
        bitmap: transferable,
        width,
        height,
        foregroundPixels,
        usedExactBinary,
        despeckledPixels,
        detectedGrayscaleMode,
        elapsedMs: Math.round(performance.now() - startMs),
      },
      [transferable],
    );
  } catch (err) {
    if (preview !== null) {
      try {
        preview.free();
      } catch {
        // Ignore cleanup errors when unwinding after failure.
      }
    }
    if (bitmap !== null) {
      bitmap.close();
    }
    const { code, message } = extractErrorDetails(err);
    postMessageTyped({
      type: 'PREVIEW_ERROR',
      requestId: req.requestId,
      code,
      message,
    });
  }
}

workerScope.onmessage = (event: MessageEvent<WorkerInMessage>) => {
  const req = event.data;
  if (!req) {
    return;
  }

  if (req.type === 'ENCODE_PAGES') {
    void handleEncodePages(req);
    return;
  }

  if (req.type === 'ENCODE_WEBP_PAGES') {
    void handleEncodeWebpPages(req);
    return;
  }

  if (req.type === 'PREVIEW_CLEAR') {
    cachedPreview = null;
    return;
  }

  if (req.type === 'PREVIEW_PAGE') {
    void handlePreviewPage(req);
  }
};
