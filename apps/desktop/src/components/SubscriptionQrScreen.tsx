// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { ImageIcon, X } from "lucide-react";
import { t, type MessageKey } from "@/lib/i18n";
import {
  decodeQrFile,
  decodeQrFromSource,
  subscriptionFromQr,
  type ScannedSubscription,
} from "@/lib/subscriptionQr";

type DetectedBarcode = { rawValue: string };

type BarcodeDetectorInstance = {
  detect(source: CanvasImageSource): Promise<DetectedBarcode[]>;
};

type BarcodeDetectorCtor = {
  new (options?: { formats?: string[] }): BarcodeDetectorInstance;
  getSupportedFormats?: () => Promise<string[]>;
};

type CameraProblem = "unavailable" | "denied" | "no-camera";
type Notice = CameraProblem | "unsupported" | "photo-empty" | "photo-failed";

const NOTICE_KEY = {
  unavailable: "subs.importQrUnavailable",
  denied: "subs.importQrDenied",
  "no-camera": "subs.importQrNoCamera",
  unsupported: "subs.importQrUnsupported",
  "photo-empty": "subs.importQrPhotoEmpty",
  "photo-failed": "subs.importQrPhotoFailed",
} as const satisfies Record<Notice, MessageKey>;

function barcodeDetector(): BarcodeDetectorCtor | null {
  const ctor = (globalThis as { BarcodeDetector?: BarcodeDetectorCtor }).BarcodeDetector;
  return typeof ctor === "function" ? ctor : null;
}

async function openDetector(): Promise<BarcodeDetectorInstance | null> {
  const Ctor = barcodeDetector();
  if (!Ctor) return null;
  try {
    if (typeof Ctor.getSupportedFormats === "function") {
      const formats = await Ctor.getSupportedFormats();
      if (!formats.includes("qr_code")) return null;
    }
    return new Ctor({ formats: ["qr_code"] });
  } catch {
    return null;
  }
}

async function openCamera(): Promise<MediaStream> {
  const devices = navigator.mediaDevices;
  if (!devices?.getUserMedia) throw new Error("no media devices");
  try {
    return await devices.getUserMedia({
      audio: false,
      video: { facingMode: { ideal: "environment" } },
    });
  } catch (error) {
    if (error instanceof DOMException && error.name === "OverconstrainedError") {
      return devices.getUserMedia({ audio: false, video: true });
    }
    throw error;
  }
}

function cameraProblem(error: unknown): CameraProblem {
  if (error instanceof DOMException) {
    if (error.name === "NotAllowedError" || error.name === "PermissionDeniedError") {
      return "denied";
    }
    if (error.name === "NotFoundError" || error.name === "OverconstrainedError") {
      return "no-camera";
    }
  }
  return "unavailable";
}

function SubscriptionQrScreen({
  onClose,
  onResult,
  demoAlbumScan,
  embedded = false,
}: {
  onClose: () => void;
  onResult: (value: ScannedSubscription) => void;
  /** Website demo: the album button returns this subscription instead of a photo. */
  demoAlbumScan?: ScannedSubscription;
  /** Fill the parent dialog. The home screen portals a standalone scanner. */
  embedded?: boolean;
}) {
  const videoRef = useRef<HTMLVideoElement>(null);
  const albumRef = useRef<HTMLInputElement>(null);
  const onResultRef = useRef(onResult);
  onResultRef.current = onResult;
  const [notice, setNotice] = useState<Notice | null>(null);
  const [readingPhoto, setReadingPhoto] = useState(false);

  useEffect(() => {
    const video = videoRef.current;
    if (!video) return;
    let cancelled = false;
    let timer = 0;
    let stream: MediaStream | null = null;
    const seen = new Set<string>();

    const stop = () => {
      cancelled = true;
      window.clearTimeout(timer);
      stream?.getTracks().forEach((track) => track.stop());
      stream = null;
    };

    void (async () => {
      const detector = await openDetector();
      if (cancelled) return;
      try {
        stream = await openCamera();
      } catch (error) {
        if (!cancelled) setNotice(cameraProblem(error));
        return;
      }
      if (cancelled) {
        stream.getTracks().forEach((track) => track.stop());
        return;
      }
      try {
        video.srcObject = stream;
      } catch {
        // jsdom has no media pipeline. Detection still runs when readyState is stubbed.
      }
      await Promise.resolve(video.play()).catch(() => undefined);

      const tick = async () => {
        if (cancelled) return;
        if (video.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA) {
          try {
            const raw = detector
              ? (await detector.detect(video)).find((code) => code.rawValue.trim())?.rawValue
              : decodeQrFromSource(video, video.videoWidth, video.videoHeight, 480);
            const text = raw?.trim();
            if (text && !seen.has(text)) {
              seen.add(text);
              const parsed = subscriptionFromQr(text);
              if (!parsed) setNotice("unsupported");
              else onResultRef.current(parsed);
            }
          } catch {
            // A frame can fail while the camera is still starting.
          }
        }
        if (!cancelled) timer = window.setTimeout(() => void tick(), 200);
      };
      void tick();
    })();

    return stop;
  }, []);

  async function readPhoto(file: File) {
    setReadingPhoto(true);
    setNotice(null);
    try {
      const raw = await decodeQrFile(file);
      const parsed = raw ? subscriptionFromQr(raw) : null;
      if (!parsed) setNotice(raw ? "unsupported" : "photo-empty");
      else onResultRef.current(parsed);
    } catch {
      setNotice("photo-failed");
    } finally {
      setReadingPhoto(false);
    }
  }

  const frame = (
    <div
      role={embedded ? undefined : "dialog"}
      aria-modal={embedded ? undefined : true}
      aria-label={embedded ? undefined : t("subs.importQrTitle")}
      data-testid="sub-import-qr-screen"
      style={embedded ? undefined : { zIndex: 80 }}
      className={
        embedded
          ? "relative flex h-full min-h-0 w-full flex-1 flex-col bg-black text-white"
          : "pointer-events-auto fixed inset-0 z-[80] flex flex-col bg-black text-white"
      }
      onKeyDown={
        embedded
          ? undefined
          : (event) => {
              if (event.key !== "Escape") return;
              event.stopPropagation();
              onClose();
            }
      }
    >
      <video
        ref={videoRef}
        muted
        playsInline
        autoPlay
        aria-hidden="true"
        data-testid="sub-import-qr-video"
        className="absolute inset-0 size-full object-cover"
      />
      <div
        aria-hidden="true"
        className="pointer-events-none absolute inset-0 flex items-center justify-center"
      >
        <div className="size-[min(72vw,18rem)] rounded-3xl shadow-[0_0_0_999px_rgb(0_0_0/0.45)] ring-1 ring-white/80" />
      </div>
      <header className="relative z-10 flex items-center gap-3 px-4 pt-[max(0.75rem,env(safe-area-inset-top),var(--ice-status-inset,0px))]">
        <button
          type="button"
          className="flex size-11 items-center justify-center rounded-full bg-black/45 text-white outline-none backdrop-blur-md focus-visible:ring-2 focus-visible:ring-white"
          aria-label={t("subs.importQrClose")}
          onClick={onClose}
        >
          <X className="size-5" aria-hidden="true" />
        </button>
        <h2 className="font-heading text-sm font-medium" aria-hidden={embedded || undefined}>
          {t("subs.importQrTitle")}
        </h2>
      </header>
      <div className="relative z-10 mt-auto flex flex-col items-center gap-3 px-4 pb-[max(1.25rem,env(safe-area-inset-bottom),var(--ice-nav-inset,0px))]">
        <p className="max-w-xs text-center text-sm text-white/90">
          {notice ? t(NOTICE_KEY[notice]) : t("subs.importQrHint")}
        </p>
        <button
          type="button"
          className="inline-flex h-11 items-center gap-2 rounded-full bg-white px-4 text-sm font-medium text-black outline-none focus-visible:ring-2 focus-visible:ring-white disabled:opacity-60"
          disabled={readingPhoto}
          onClick={() => {
            if (demoAlbumScan) {
              onResultRef.current(demoAlbumScan);
              return;
            }
            albumRef.current?.click();
          }}
        >
          <ImageIcon className="size-4" aria-hidden="true" />
          {t("subs.importQrAlbum")}
        </button>
        <input
          ref={albumRef}
          type="file"
          accept="image/*"
          tabIndex={-1}
          aria-hidden="true"
          data-testid="sub-import-qr-album"
          className="sr-only"
          onChange={(event) => {
            const file = event.target.files?.[0];
            event.target.value = "";
            if (file) void readPhoto(file);
          }}
        />
      </div>
    </div>
  );

  if (embedded) return frame;
  return createPortal(frame, document.body);
}

export { SubscriptionQrScreen };
