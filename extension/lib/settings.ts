import { browser } from 'wxt/browser';
import {
  DEFAULT_ENCODER_SETTINGS,
  type EncoderSettings,
  type GrayscaleMode,
  type WebpMode,
} from './types';

const SETTINGS_KEY = 'sambig2_encoder_settings_v2';

export const WOLF_WINDOW_MIN = 3;
export const WOLF_WINDOW_MAX = 1001;

const VALID_GRAYSCALE_MODES: ReadonlySet<GrayscaleMode> = new Set<GrayscaleMode>([
  'auto',
  'bt709',
  'bt601',
  'minChannel',
  'maxChannel',
  'redChannel',
  'greenChannel',
  'blueChannel',
  'autoPca',
]);

export function sanitizeSettings(raw: unknown): EncoderSettings {
  if (!raw || typeof raw !== 'object') {
    return { ...DEFAULT_ENCODER_SETTINGS };
  }
  const obj = raw as Partial<EncoderSettings>;

  const grayscaleMode =
    typeof obj.grayscaleMode === 'string' &&
    VALID_GRAYSCALE_MODES.has(obj.grayscaleMode as GrayscaleMode)
      ? (obj.grayscaleMode as GrayscaleMode)
      : DEFAULT_ENCODER_SETTINGS.grayscaleMode;

  const alphaMatte =
    typeof obj.alphaMatte === 'number' && Number.isFinite(obj.alphaMatte)
      ? Math.max(0, Math.min(255, Math.round(obj.alphaMatte)))
      : DEFAULT_ENCODER_SETTINGS.alphaMatte;

  const dcciThreshold =
    typeof obj.dcciThreshold === 'number' && Number.isFinite(obj.dcciThreshold)
      ? Math.max(1.0, Math.min(5.0, Math.round(obj.dcciThreshold * 100) / 100))
      : DEFAULT_ENCODER_SETTINGS.dcciThreshold;

  const dcciExponent =
    typeof obj.dcciExponent === 'number' && Number.isFinite(obj.dcciExponent)
      ? Math.max(0, Math.min(16, Math.round(obj.dcciExponent)))
      : DEFAULT_ENCODER_SETTINGS.dcciExponent;

  // Currently only zoom ratio 2 is supported by the DCCI engine.
  const dcciZoomRatio =
    typeof obj.dcciZoomRatio === 'number' && Math.round(obj.dcciZoomRatio) === 2
      ? 2
      : DEFAULT_ENCODER_SETTINGS.dcciZoomRatio;

  const webpMode: WebpMode =
    obj.webpMode === 'binarized' || obj.webpMode === 'grayscale'
      ? obj.webpMode
      : DEFAULT_ENCODER_SETTINGS.webpMode;

  const binarize =
    obj.binarize === 'auto' || obj.binarize === 'wolfJolion' || obj.binarize === 'threshold'
      ? obj.binarize
      : DEFAULT_ENCODER_SETTINGS.binarize;
  const mode =
    obj.mode === 'auto' || obj.mode === 'symbolText' || obj.mode === 'genericOnly'
      ? obj.mode
      : DEFAULT_ENCODER_SETTINGS.mode;
  const residual =
    obj.residual === 'auto' ||
    obj.residual === 'genericRegion' ||
    obj.residual === 'refinementRegion'
      ? obj.residual
      : DEFAULT_ENCODER_SETTINGS.residual;

  const wolfWindowSize =
    typeof obj.wolfWindowSize === 'number' && Number.isFinite(obj.wolfWindowSize)
      ? Math.max(WOLF_WINDOW_MIN, Math.min(WOLF_WINDOW_MAX, Math.round(obj.wolfWindowSize)))
      : DEFAULT_ENCODER_SETTINGS.wolfWindowSize;

  const wolfK =
    typeof obj.wolfK === 'number' && Number.isFinite(obj.wolfK)
      ? Math.max(-2, Math.min(2, obj.wolfK))
      : DEFAULT_ENCODER_SETTINGS.wolfK;

  const threshold =
    typeof obj.threshold === 'number' && Number.isFinite(obj.threshold)
      ? Math.max(0, Math.min(255, Math.round(obj.threshold)))
      : DEFAULT_ENCODER_SETTINGS.threshold;

  const despeckleArea =
    typeof obj.despeckleArea === 'number' && Number.isFinite(obj.despeckleArea)
      ? Math.max(2, Math.min(1000, Math.round(obj.despeckleArea)))
      : DEFAULT_ENCODER_SETTINGS.despeckleArea;

  const dpi =
    typeof obj.dpi === 'number' && Number.isFinite(obj.dpi) && obj.dpi > 0
      ? Math.max(36, Math.min(2400, Math.round(obj.dpi)))
      : null;

  return {
    grayscaleMode,
    alphaMatte,
    invert: Boolean(obj.invert),
    dcciEnabled: Boolean(obj.dcciEnabled),
    dcciThreshold,
    dcciExponent,
    dcciZoomRatio,
    webpMode,
    binarize,
    wolfWindowSize,
    wolfK,
    threshold,
    despeckleEnabled: Boolean(obj.despeckleEnabled),
    despeckleArea,
    mode,
    residual,
    inlineRefinement:
      typeof obj.inlineRefinement === 'boolean'
        ? obj.inlineRefinement
        : DEFAULT_ENCODER_SETTINGS.inlineRefinement,
    tpgdon:
      typeof obj.tpgdon === 'boolean' ? obj.tpgdon : DEFAULT_ENCODER_SETTINGS.tpgdon,
    dpi,
    title: typeof obj.title === 'string' ? obj.title : '',
    author: typeof obj.author === 'string' ? obj.author : '',
    clearQueueAfterExport: Boolean(obj.clearQueueAfterExport),
  };
}

export async function loadSettings(): Promise<EncoderSettings> {
  const stored = await browser.storage.local.get(SETTINGS_KEY);
  return sanitizeSettings(stored[SETTINGS_KEY]);
}

export async function saveSettings(settings: EncoderSettings): Promise<EncoderSettings> {
  const sanitized = sanitizeSettings(settings);
  await browser.storage.local.set({ [SETTINGS_KEY]: sanitized });
  return sanitized;
}
