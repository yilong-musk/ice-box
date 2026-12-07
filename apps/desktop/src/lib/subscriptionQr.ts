// SPDX-License-Identifier: GPL-3.0-or-later

import jsQR from "jsqr";

/**
 * A subscription QR is usually an https link. Some clients wrap that link in
 * an install URI (`clash://install-config?url=…`, `sing-box://import-remote-profile?url=…`),
 * and the `url` value may itself be base64. A small sing-box document can also
 * be the code. Node share links are not subscriptions.
 */
export type ScannedSubscription =
  | { kind: "url"; url: string; name?: string }
  | { kind: "file"; content: string };

const NAME_LIMIT = 200;

export function subscriptionFromQr(raw: string): ScannedSubscription | null {
  const text = unwrap(raw);
  if (!text) return null;
  if (isHttpUrl(text)) return { kind: "url", url: text };

  const linked = urlFromInstallLink(text);
  if (linked) return linked;

  const decoded = fromBase64Payload(text);
  if (decoded) return decoded;

  if (isSingBoxDocument(text)) return { kind: "file", content: text };
  return null;
}

function unwrap(raw: string): string {
  const text = raw.replace(/^\uFEFF/, "").trim();
  if (
    (text.startsWith('"') && text.endsWith('"')) ||
    (text.startsWith("'") && text.endsWith("'"))
  ) {
    return text.slice(1, -1).trim();
  }
  return text;
}

function isHttpUrl(value: string): boolean {
  try {
    const url = new URL(value);
    return (url.protocol === "http:" || url.protocol === "https:") && url.hostname.length > 0;
  } catch {
    return false;
  }
}

/** `clash://` and `sing-box://` install links. Other schemes are node shares. */
const INSTALL_LINK_PROTOCOLS = new Set(["clash:", "sing-box:"]);

function urlFromInstallLink(text: string): ScannedSubscription | null {
  let url: URL;
  try {
    url = new URL(text);
  } catch {
    return null;
  }
  if (!INSTALL_LINK_PROTOCOLS.has(url.protocol)) return null;
  const embedded = url.searchParams.get("url");
  if (!embedded) return null;
  const resolved = resolveEmbeddedUrl(embedded);
  if (!resolved) return null;
  const name = url.searchParams.get("name")?.trim().slice(0, NAME_LIMIT);
  return { kind: "url", url: resolved, name: name || undefined };
}

function resolveEmbeddedUrl(value: string): string | null {
  const text = value.trim();
  if (isHttpUrl(text)) return text;
  const decoded = decodeBase64(text);
  if (decoded && isHttpUrl(decoded.trim())) return decoded.trim();
  return null;
}

function fromBase64Payload(text: string): ScannedSubscription | null {
  const decoded = decodeBase64(text);
  if (!decoded) return null;
  const body = decoded.trim();
  if (isHttpUrl(body)) return { kind: "url", url: body };
  if (isSingBoxDocument(body)) return { kind: "file", content: body };
  return null;
}

/** Same cheap sniff as `detect_format` in ice-subscription. */
function isSingBoxDocument(text: string): boolean {
  const trimmed = text.trimStart();
  return (
    trimmed.startsWith("{") &&
    (trimmed.includes('"outbounds"') || trimmed.includes('"endpoints"'))
  );
}

/** Downscale a camera frame or photo and read one QR payload, if present. */
export function decodeQrFromSource(
  source: CanvasImageSource,
  sourceWidth: number,
  sourceHeight: number,
  maxEdge: number,
): string | null {
  if (!sourceWidth || !sourceHeight) return null;
  const scale = Math.min(1, maxEdge / Math.max(sourceWidth, sourceHeight));
  const width = Math.max(1, Math.round(sourceWidth * scale));
  const height = Math.max(1, Math.round(sourceHeight * scale));
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const ctx = canvas.getContext("2d", { willReadFrequently: true });
  if (!ctx) return null;
  ctx.drawImage(source, 0, 0, width, height);
  const image = ctx.getImageData(0, 0, width, height);
  return jsQR(image.data, width, height, { inversionAttempts: "attemptBoth" })?.data ?? null;
}

function readAsDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      resolve(typeof reader.result === "string" ? reader.result : "");
    };
    reader.onerror = () => {
      reject(reader.error ?? new Error("read failed"));
    };
    reader.readAsDataURL(file);
  });
}

function loadImage(src: string): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const image = new Image();
    image.onload = () => resolve(image);
    image.onerror = () => reject(new Error("image"));
    image.src = src;
  });
}

/** Read a QR from a gallery photo. `null` means the picture has no QR code. */
export async function decodeQrFile(file: File): Promise<string | null> {
  const image = await loadImage(await readAsDataUrl(file));
  const width = image.naturalWidth || image.width;
  const height = image.naturalHeight || image.height;
  if (!width || !height) throw new Error("image");
  return decodeQrFromSource(image, width, height, 1600);
}

function decodeBase64(value: string): string | null {
  const compact = value.replace(/\s/g, "");
  if (compact.length < 8 || !/^[A-Za-z0-9+/_-]+={0,2}$/.test(compact)) return null;
  const padded = compact.replace(/-/g, "+").replace(/_/g, "/");
  const aligned = padded + "=".repeat((4 - (padded.length % 4)) % 4);
  try {
    const binary = atob(aligned);
    const bytes = Uint8Array.from(binary, (char) => char.charCodeAt(0));
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    return null;
  }
}
