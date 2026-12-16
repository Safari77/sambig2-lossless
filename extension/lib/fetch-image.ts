import { deriveImageFilename } from './filename';

export interface FetchedImage {
  blob: Blob;
  filename: string;
  sourceUrl: string;
}

export async function dataUrlToBlob(dataUrl: string): Promise<Blob> {
  const response = await fetch(dataUrl);
  if (!response.ok) {
    throw new Error('Failed to decode inline image data URL');
  }
  const blob = await response.blob();
  if (blob.size === 0) {
    throw new Error('Inline image data is empty');
  }
  return blob;
}

export async function fetchImageBlob(
  url: string,
  fallbackName?: string,
): Promise<FetchedImage> {
  if (url.startsWith('data:')) {
    const blob = await dataUrlToBlob(url);
    return {
      blob,
      filename: deriveImageFilename(url, blob.type, fallbackName),
      sourceUrl: url,
    };
  }

  let response: Response;
  try {
    response = await fetch(url, {
      credentials: 'include',
    });
  } catch (err) {
    const detail = err instanceof Error ? err.message : String(err);
    throw new Error(`Could not fetch image (${detail}). Verify host permissions or network access.`);
  }

  if (!response.ok) {
    throw new Error(`Image request failed with HTTP ${response.status} ${response.statusText}`.trim());
  }

  const headerMime = response.headers.get('content-type')?.split(';')[0]?.trim().toLowerCase();
  const blob = await response.blob();
  const mime = (blob.type || headerMime || '').toLowerCase();

  if (blob.size === 0) {
    throw new Error('Fetched image is empty (0 bytes).');
  }

  if (mime.startsWith('text/html') || mime === 'application/xhtml+xml') {
    throw new Error('URL returned an HTML page instead of an image.');
  }

  return {
    blob,
    filename: deriveImageFilename(url, mime, fallbackName),
    sourceUrl: url,
  };
}
