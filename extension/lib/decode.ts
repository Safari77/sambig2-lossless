export interface DecodedRgbaImage {
  rgba: Uint8Array;
  width: number;
  height: number;
}

/**
 * Decodes an image Blob in the browser with EXIF orientation applied and extracts
 * upright, unpremultiplied `RGBA8` pixels (`Uint8Array` of length `width * height * 4`).
 *
 * Alpha compositing onto `alphaMatte`, color-to-grayscale conversion (`GrayscaleMode`),
 * optional 2x DCCI grayscale upscaling, and binarization run inside WebAssembly so
 * color channels and transparency remain intact for all grayscale modes.
 */
export async function decodeImageToPixels(blob: Blob): Promise<DecodedRgbaImage> {
  const bitmap = await createImageBitmap(blob, {
    imageOrientation: 'from-image',
  });

  try {
    const width = bitmap.width;
    const height = bitmap.height;
    if (width <= 0 || height <= 0) {
      throw new Error(`Decoded image has invalid dimensions ${width}x${height}`);
    }

    const canvas = new OffscreenCanvas(width, height);
    const ctx = canvas.getContext('2d', { willReadFrequently: true });
    if (!ctx) {
      throw new Error('Failed to acquire 2D context on OffscreenCanvas');
    }

    ctx.drawImage(bitmap, 0, 0);
    const { data } = ctx.getImageData(0, 0, width, height);

    // Immediately shrink the canvas to release pixel backing memory.
    canvas.width = 0;
    canvas.height = 0;

    const rgba = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
    return { rgba, width, height };
  } finally {
    bitmap.close();
  }
}
