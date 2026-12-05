// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * Home connection panel: session totals plus the busiest live connections.
 * `getConnectionStats` already caps the rows at 100 and sorts them; this
 * card scrolls that list.
 */

import { useEffect, useState } from "react";
import { ArrowDown, ArrowUp, ArrowUpRight, Cable, type LucideIcon } from "lucide-react";
import { api, formatInvokeError, type ConnectionRow } from "@/api/client";
import { Button } from "@/components/ui/button";
import { Card, CardContent } from "@/components/ui/card";
import { ScrollArea } from "@/components/ui/scroll-area";
import { connectionChain, connectionTarget, processName } from "@/lib/connections";
import { t } from "@/lib/i18n";
import { formatBytes } from "@/lib/traffic";
import { TONE_WASH } from "@/lib/tone";
import { cn } from "@/lib/utils";

const POLL_MS = 1000;
/** Consecutive failed polls before the figures are dropped as stale; matches
 * the traffic chart. */
const FAILURE_THRESHOLD = 3;

type Snapshot = {
  count: number;
  upload: number;
  download: number;
  connections: ConnectionRow[];
};

type Props = {
  running: boolean;
  /** When false the card keeps its last figures and stops polling. */
  active: boolean;
  /** Hold the last figures without polling, e.g. while the mode switch or a
   * start/stop is in flight; the traffic chart pauses on the same states. */
  paused?: boolean;
  /** Opens the Connections page. The corner button is omitted when absent. */
  onOpen?: () => void;
  className?: string;
};

function StatCell({
  icon: Icon,
  label,
  value,
  tone,
  testId,
  className,
}: {
  icon: LucideIcon;
  label: string;
  value: string;
  tone: "neutral" | "down" | "up";
  testId: string;
  className?: string;
}) {
  return (
    <div className={cn("flex w-full min-w-0 items-center justify-start gap-1.5 px-3", className)}>
      <span
        aria-hidden="true"
        className={cn(
          "flex size-5 shrink-0 items-center justify-center rounded-md",
          TONE_CHIP[tone],
        )}
      >
        <Icon className="size-3" />
      </span>
      <div className="flex min-w-0 flex-col">
        <span className="truncate text-[10px] font-medium leading-3 text-muted-foreground">
          {label}
        </span>
        <span
          dir="ltr"
          className="truncate font-mono text-xs font-semibold leading-4 tracking-tight tabular-nums text-foreground rtl:text-right"
          title={value}
          data-testid={testId}
        >
          {value}
        </span>
      </div>
    </div>
  );
}

const TONE_CHIP = {
  neutral: "bg-muted text-foreground",
  down: "bg-traffic-down/10 text-traffic-down",
  up: "bg-traffic-up/10 text-traffic-up",
} as const;

function ConnectionLine({
  row,
  usage,
}: {
  row: ConnectionRow;
  /** Upload plus download relative to the largest total in the preview, 0 to 1. */
  usage: number;
}) {
  const target = connectionTarget(row) || t("common.dash");
  const process = processName(row.process_path);
  const chain = connectionChain(row);
  const detail = [process, chain].filter(Boolean).join(" · ") || t("common.dash");
  return (
    <div
      role="listitem"
      className="relative grid grid-cols-[minmax(0,1fr)_auto] items-center gap-x-3 px-0.5 py-1"
      data-testid="home-connection-row"
    >
      {usage > 0 ? (
        <div
          aria-hidden="true"
          className={cn(
            "pointer-events-none absolute inset-y-0 start-0 bg-linear-to-r rtl:bg-linear-to-l",
            TONE_WASH.ok,
          )}
          style={{ width: `${usage * 100}%` }}
          data-testid="home-connection-usage"
        />
      ) : null}
      <div className="relative min-w-0">
        <span
          className="block truncate text-xs font-medium"
          title={target}
          data-testid="home-connection-target"
          data-selectable=""
        >
          {target}
        </span>
        <p
          className="truncate text-[11px] leading-4 text-muted-foreground"
          title={detail}
          data-testid="home-connection-detail"
          data-selectable=""
        >
          {detail}
        </p>
      </div>
      <span
        dir="ltr"
        className="relative whitespace-nowrap font-mono text-[11px] tabular-nums text-muted-foreground"
        data-testid="home-connection-traffic"
      >
        <span className="text-traffic-down">↓</span> {formatBytes(row.download)}{" "}
        <span className="text-traffic-up">↑</span> {formatBytes(row.upload)}
      </span>
    </div>
  );
}

export function ConnectionStatsCard({
  running,
  active,
  paused = false,
  onOpen,
  className,
}: Props) {
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!running) {
      setSnapshot(null);
      setError(null);
      return;
    }
    if (!active || paused) return;
    let cancelled = false;
    let timer = 0;
    let failures = 0;
    // Each poll is scheduled after the previous one settles, so a slow core
    // never has two reads in flight.
    const tick = async () => {
      if (document.visibilityState !== "hidden") {
        try {
          const next = await api.getConnectionStats();
          if (!cancelled) {
            failures = 0;
            setError(null);
            setSnapshot(
              next.running
                ? {
                    count: next.count,
                    upload: next.upload_total,
                    download: next.download_total,
                    connections: next.connections,
                  }
                : null,
            );
          }
        } catch (e) {
          // A single miss keeps the last figures; a run of them means the
          // core stopped answering, so stale numbers must not look live.
          failures += 1;
          if (!cancelled && failures >= FAILURE_THRESHOLD) {
            setSnapshot(null);
            setError(formatInvokeError(e));
          }
        }
      }
      if (!cancelled) timer = window.setTimeout(() => void tick(), POLL_MS);
    };
    void tick();
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [running, active, paused]);

  const dash = "—";
  const rows = snapshot?.connections ?? [];
  const maxTotal = rows.reduce((max, row) => Math.max(max, row.upload + row.download), 0);
  const empty = !running
    ? t("connections.stopped")
    : error
      ? t("traffic.samplingInterrupted", { error })
      : snapshot && rows.length === 0
        ? t("connections.empty")
        : null;

  return (
    <Card
      size="sm"
      className={cn("min-h-0 w-full min-w-0", className)}
      data-testid="home-connection-stats"
    >
      <CardContent className="flex min-h-0 flex-1 flex-col gap-2 overflow-hidden">
        <div className="-mx-(--card-spacing) flex shrink-0 items-start">
          <div className="grid min-w-0 flex-1 grid-cols-3 divide-x divide-border/70 rtl:divide-x-reverse">
            <StatCell
              icon={Cable}
              label={t("home.stats.connections")}
              value={snapshot ? String(snapshot.count) : dash}
              tone="neutral"
              testId="home-stats-connections"
            />
            <StatCell
              icon={ArrowDown}
              label={t("home.stats.download")}
              value={snapshot ? formatBytes(snapshot.download) : dash}
              tone="down"
              testId="home-stats-download"
            />
            <StatCell
              icon={ArrowUp}
              label={t("home.stats.upload")}
              value={snapshot ? formatBytes(snapshot.upload) : dash}
              tone="up"
              testId="home-stats-upload"
            />
          </div>
          {onOpen ? (
            <Button
              type="button"
              variant="ghost"
              size="icon-xs"
              className="-mt-1.5 me-1.5 shrink-0 text-muted-foreground"
              aria-label={t("home.openConnections")}
              title={t("home.openConnections")}
              data-testid="home-open-connections"
              onClick={onOpen}
            >
              <ArrowUpRight className="rtl:-scale-x-100" />
            </Button>
          ) : null}
        </div>
        {empty ? (
          <p
            className="my-auto text-pretty text-center text-xs text-muted-foreground"
            data-testid="home-connections-empty"
          >
            {empty}
          </p>
        ) : (
          <ScrollArea type="scroll" scrollHideDelay={600} className="min-h-0 flex-1 overflow-hidden">
            <div role="list" aria-label={t("connections.listAria")} className="flex flex-col">
              {rows.map((row) => (
                <ConnectionLine
                  key={row.id}
                  row={row}
                  usage={maxTotal > 0 ? (row.upload + row.download) / maxTotal : 0}
                />
              ))}
            </div>
          </ScrollArea>
        )}
      </CardContent>
    </Card>
  );
}
