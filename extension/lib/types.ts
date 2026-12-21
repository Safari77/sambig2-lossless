export type GrayscaleMode =
  | 'auto'
  | 'bt709'
  | 'bt601'
  | 'minChannel'
  | 'maxChannel'
  | 'redChannel'
  | 'greenChannel'
  | 'blueChannel'
  | 'autoPca';
export type WebpMode = 'binarized' | 'grayscale';
export type BinarizeMode = 'auto' | 'wolfJolion' | 'threshold';
export type EncodingMode = 'auto' | 'symbolText' | 'genericOnly';
export type ResidualStrategy = 'auto' | 'genericRegion' | 'refinementRegion';

export interface QueueItem {
  id: string;
  order: number;
  blob: Blob;
  filename: string;
  sourceUrl: string;
  addedAt: number;
}

export interface TransientJobItem {
  blob: Blob;
  filename: string;
}

export interface TransientJob {
  jobId: string;
  items: TransientJobItem[];
  createdAt: number;
}

export interface EncoderSettings {
  grayscaleMode: GrayscaleMode;
  alphaMatte: number;
  invert: boolean;
  dcciEnabled: boolean;
  dcciThreshold: number;
  dcciExponent: number;
  dcciZoomRatio: number;
  webpMode: WebpMode;
  binarize: BinarizeMode;
  wolfWindowSize: number;
  wolfK: number;
  threshold: number;
  despeckleEnabled: boolean;
  despeckleArea: number;
  mode: EncodingMode;
  residual: ResidualStrategy;
  inlineRefinement: boolean;
  tpgdon: boolean;
  dpi: number | null;
  title: string;
  author: string;
  clearQueueAfterExport: boolean;
}

export const DEFAULT_ENCODER_SETTINGS: EncoderSettings = {
  grayscaleMode: 'bt709',
  alphaMatte: 255,
  invert: false,
  dcciEnabled: false,
  dcciThreshold: 1.15,
  dcciExponent: 5,
  dcciZoomRatio: 2,
  webpMode: 'binarized',
  binarize: 'auto',
  wolfWindowSize: 15,
  wolfK: 0.5,
  threshold: 128,
  despeckleEnabled: false,
  despeckleArea: 10,
  mode: 'genericOnly',
  residual: 'auto',
  inlineRefinement: true,
  tpgdon: true,
  dpi: null,
  title: '',
  author: '',
  clearQueueAfterExport: false,
};

export function toWasmOptionsJson(settings: EncoderSettings): string {
  const options: Record<string, unknown> = {
    grayscaleMode: settings.grayscaleMode,
    alphaMatte: Math.min(255, Math.max(0, Math.round(settings.alphaMatte))),
    invert: settings.invert,
    webpMode: settings.webpMode,
    binarize: settings.binarize,
    wolfWindowSize: Math.max(1, Math.round(settings.wolfWindowSize)),
    wolfK: Number.isFinite(settings.wolfK) ? settings.wolfK : 0.5,
    threshold: Math.min(255, Math.max(0, Math.round(settings.threshold))),
    mode: settings.mode,
    residual: settings.residual,
    inlineRefinement: settings.inlineRefinement,
    tpgdon: settings.tpgdon,
  };

  if (settings.dcciEnabled) {
    options.dcci = {
      threshold:
        Number.isFinite(settings.dcciThreshold) && settings.dcciThreshold >= 1.0
          ? settings.dcciThreshold
          : 1.15,
      exponent: Math.max(0, Math.round(settings.dcciExponent)),
      zoomRatio: Math.round(settings.dcciZoomRatio),
    };
  }

  if (settings.despeckleEnabled && settings.despeckleArea > 1) {
    options.despeckleArea = Math.round(settings.despeckleArea);
  }
  if (settings.dpi !== null && Number.isFinite(settings.dpi) && settings.dpi > 0) {
    options.dpi = Math.round(settings.dpi);
  }
  const title = settings.title.trim();
  if (title.length > 0) {
    options.title = title;
  }
  const author = settings.author.trim();
  if (author.length > 0) {
    options.author = author;
  }

  return JSON.stringify(options);
}

export interface EncodeInputPage {
  blob: Blob;
  filename: string;
}

export interface WorkerEncodeRequest {
  type: 'ENCODE_PAGES';
  jobId: string;
  pages: EncodeInputPage[];
  optionsJson: string;
}

export interface WorkerEncodeWebpRequest {
  type: 'ENCODE_WEBP_PAGES';
  jobId: string;
  pages: EncodeInputPage[];
  optionsJson: string;
}

export interface WorkerPreviewRequest {
  type: 'PREVIEW_PAGE';
  requestId: number;
  itemId: string;
  blob?: Blob;
  optionsJson: string;
}

export interface WorkerPreviewClearRequest {
  type: 'PREVIEW_CLEAR';
}

export type WorkerInMessage =
  | WorkerEncodeRequest
  | WorkerEncodeWebpRequest
  | WorkerPreviewRequest
  | WorkerPreviewClearRequest;

export type WorkerStage = 'decoding' | 'binarizing' | 'encoding';

export interface WorkerProgressMessage {
  type: 'PROGRESS';
  jobId: string;
  stage: WorkerStage;
  pageIndex: number;
  totalPages: number;
  filename: string;
}

export interface WorkerDoneMessage {
  type: 'DONE';
  jobId: string;
  pdfBuffer: ArrayBuffer;
  byteLength: number;
  pageCount: number;
  rawBitmapBytes: number;
  detectedGrayscaleModes: string[];
  elapsedMs: number;
}

export interface WorkerWebpPageItem {
  filename: string;
  webpBuffer: ArrayBuffer;
  byteLength: number;
  width: number;
  height: number;
  rawBytes: number;
  detectedGrayscaleMode: string | null;
}

export interface WorkerWebpDoneMessage {
  type: 'WEBP_DONE';
  jobId: string;
  pages: WorkerWebpPageItem[];
  elapsedMs: number;
}

export interface WorkerErrorMessage {
  type: 'ERROR';
  jobId: string;
  code: string;
  message: string;
}

export interface WorkerPreviewDoneMessage {
  type: 'PREVIEW_DONE';
  requestId: number;
  itemId: string;
  bitmap: ImageBitmap;
  width: number;
  height: number;
  foregroundPixels: number;
  usedExactBinary: boolean;
  despeckledPixels: number;
  detectedGrayscaleMode: string | null;
  elapsedMs: number;
}

export interface WorkerPreviewErrorMessage {
  type: 'PREVIEW_ERROR';
  requestId: number;
  code: string;
  message: string;
}

export type WorkerOutMessage =
  | WorkerProgressMessage
  | WorkerDoneMessage
  | WorkerWebpDoneMessage
  | WorkerErrorMessage
  | WorkerPreviewDoneMessage
  | WorkerPreviewErrorMessage;

export interface OffscreenEncodeRequest {
  target: 'offscreen';
  type: 'OFFSCREEN_ENCODE_JOB';
  source: 'queue' | 'transient';
  jobId: string;
  settings: EncoderSettings;
}

export interface OffscreenEncodeWebpRequest {
  target: 'offscreen';
  type: 'OFFSCREEN_ENCODE_WEBP_JOB';
  source: 'queue' | 'transient';
  jobId: string;
  settings: EncoderSettings;
}

export interface OffscreenRevokeRequest {
  target: 'offscreen';
  type: 'OFFSCREEN_REVOKE_URL';
  blobUrl: string;
}

export type OffscreenRequest =
  | OffscreenEncodeRequest
  | OffscreenEncodeWebpRequest
  | OffscreenRevokeRequest;

export type OffscreenEncodeResponse =
  | {
      ok: true;
      blobUrl: string;
      byteLength: number;
      pageCount: number;
      rawBitmapBytes: number;
      elapsedMs: number;
    }
  | {
      ok: false;
      code: string;
      message: string;
    };

export interface OffscreenWebpPageLink {
  filename: string;
  blobUrl: string;
  byteLength: number;
  width: number;
  height: number;
  rawBytes: number;
  detectedGrayscaleMode: string | null;
}

export type OffscreenEncodeWebpResponse =
  | {
      ok: true;
      pages: OffscreenWebpPageLink[];
      elapsedMs: number;
    }
  | {
      ok: false;
      code: string;
      message: string;
    };

export interface PickedImagePayload {
  url: string;
  filename: string;
  dataUrl?: string;
}

export type BackgroundRuntimeMessage =
  | { type: 'QUEUE_SYNC_BADGE' }
  | { type: 'QUEUE_UPDATED'; count: number }
  | { type: 'PICKER_START' }
  | {
      type: 'PICKER_SUBMIT';
      action: 'queue' | 'build';
      items: PickedImagePayload[];
    };

export type PickerStartResponse =
  | { ok: true }
  | { ok: false; message: string };
