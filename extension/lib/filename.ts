function sanitizeBasename(raw: string): string {
  const cleaned = raw
    .replace(/[<>:"/\\|?*\u0000-\u001F]/g, '_')
    .replace(/\s+/g, ' ')
    .trim()
    .replace(/^\.+/, '');
  return cleaned.length > 0 ? cleaned.slice(0, 120) : 'image';
}

function extFromMime(mimeType?: string): string {
  const mime = (mimeType ?? '').toLowerCase().split(';')[0]?.trim();
  switch (mime) {
    case 'image/png':
      return '.png';
    case 'image/jpeg':
      return '.jpg';
    case 'image/webp':
      return '.webp';
    case 'image/avif':
      return '.avif';
    case 'image/gif':
      return '.gif';
    case 'image/bmp':
      return '.bmp';
    case 'image/tiff':
      return '.tiff';
    default:
      return '.png';
  }
}

export function deriveImageFilename(
  sourceUrl: string,
  mimeType?: string,
  fallbackName?: string,
): string {
  if (fallbackName && fallbackName.trim().length > 0) {
    return sanitizeBasename(fallbackName);
  }

  if (sourceUrl.startsWith('data:')) {
    return `clipboard-image${extFromMime(mimeType)}`;
  }

  try {
    const parsed = new URL(sourceUrl);
    const segments = parsed.pathname.split('/').filter(Boolean);
    const last = segments[segments.length - 1];
    if (last) {
      const decoded = decodeURIComponent(last);
      const base = sanitizeBasename(decoded);
      if (/\.[a-z0-9]{2,5}$/i.test(base)) {
        return base;
      }
      return `${base}${extFromMime(mimeType)}`;
    }
    return `${sanitizeBasename(parsed.hostname)}${extFromMime(mimeType)}`;
  } catch {
    return `image${extFromMime(mimeType)}`;
  }
}

export function stripImageExtension(filename: string): string {
  const sanitized = sanitizeBasename(filename);
  const stripped = sanitized.replace(/\.(png|jpe?g|webp|avif|gif|bmp|tiff?|svg|ico)$/i, '');
  return stripped.length > 0 ? stripped : 'document';
}

export function buildSinglePdfFilename(sourceFilename: string): string {
  return `${stripImageExtension(sourceFilename)}.pdf`;
}

export function buildWebpFilename(sourceFilename: string): string {
  return `${stripImageExtension(sourceFilename)}.webp`;
}

export function deduplicateWebpFilenames(sourceFilenames: string[]): string[] {
  const counts = new Map<string, number>();
  return sourceFilenames.map((source) => {
    const stem = stripImageExtension(source);
    const key = stem.toLowerCase();
    const seen = counts.get(key) ?? 0;
    counts.set(key, seen + 1);
    return seen === 0 ? `${stem}.webp` : `${stem}-${seen + 1}.webp`;
  });
}

export function buildMultiPdfFilename(pageCount: number, title?: string): string {
  const cleanTitle = title?.trim();
  if (cleanTitle) {
    return `${stripImageExtension(cleanTitle)}.pdf`;
  }
  const now = new Date();
  const stamp = [
    now.getFullYear(),
    String(now.getMonth() + 1).padStart(2, '0'),
    String(now.getDate()).padStart(2, '0'),
    '-',
    String(now.getHours()).padStart(2, '0'),
    String(now.getMinutes()).padStart(2, '0'),
  ].join('');
  return `sambig2-${pageCount}p-${stamp}.pdf`;
}

export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}
