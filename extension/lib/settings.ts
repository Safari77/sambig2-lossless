import { browser } from 'wxt/browser';
import { DEFAULT_ENCODER_SETTINGS, type EncoderSettings } from './types';

const SETTINGS_KEY = 'sambig2_encoder_settings_v2';

export function sanitizeSettings(raw: unknown): EncoderSettings {
  if (!raw || typeof raw !== 'object') {
    return { ...DEFAULT_ENCODER_SETTINGS };
  }
  const obj = raw as Partial<EncoderSettings>;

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
      ? Math.max(3, Math.min(255, Math.round(obj.wolfWindowSize)))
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
