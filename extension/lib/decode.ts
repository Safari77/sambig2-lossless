export interface DecodedLumaImage {
  luma: Uint8Array;
  width: number;
  height: number;
}

/**
 * Decodes an image Blob in the browser with EXIF orientation applied, flattens
 * any alpha channel onto opaque white (`#ffffff`), and converts RGBA pixels to
 * 8-bit Rec. 709 luminance (`Uint8Array` of length `width * height`) so the Wasm
 * copy is 4x smaller than raw RGBA.
 */
export async function decodeImageToPixels(blob: Blob): Promise<DecodedLumaImage> {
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

    // Fill opaque white before drawing so transparent PNG/WebP regions never turn black.
    ctx.fillStyle = '#ffffff';
    ctx.fillRect(0, 0, width, height);
    ctx.drawImage(bitmap, 0, 0);

    const { data } = ctx.getImageData(0, 0, width, height);

    // Immediately shrink the canvas to release pixel backing memory.
    canvas.width = 0;
    canvas.height = 0;

    const pixelCount = width * height;
    const luma = new Uint8Array(pixelCount);

    // Exact fixed-point Rec. 709 luma: (0.2126*R + 0.7152*G + 0.0722*B) rounded to nearest u8.
    // Preserves {0, 255} and uniform gray values bit-identically for exact binary detection.
    for (let i = 0, p = 0; i < pixelCount; i += 1, p += 4) {
      const r = data[p] ?? 255;
      const g = data[p + 1] ?? 255;
      const b = data[p + 2] ?? 255;
      luma[i] = ((2126 * r + 7152 * g + 722 * b + 5000) / 10000) | 0;
    }

    return { luma, width, height };
  } finally {
    bitmap.close();
  }
}
