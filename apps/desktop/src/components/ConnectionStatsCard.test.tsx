// SPDX-License-Identifier: GPL-3.0-or-later

import { act, fireEvent, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ConnectionRow } from "../api/contracts";
import { t } from "../lib/i18n";
import { ConnectionStatsCard } from "./ConnectionStatsCard";

const getConnectionStats = vi.fn();

vi.mock("../api/client", () => ({
  api: {
    getConnectionStats: (...args: unknown[]) => getConnectionStats(...args),
  },
  formatInvokeError: (err: unknown) => String(err),
}));

const MB = 1024 * 1024;

function row(patch: Partial<ConnectionRow> = {}): ConnectionRow {
  return {
    id: "c1",
    network: "tcp",
    inbound: "mixed/mixed-in",
    source: "127.0.0.1:51000",
    host: "api.github.com",
    destination_ip: "",
    destination_port: "443",
    process_path: "/usr/bin/git",
    upload: 0.6 * MB,
    download: 18 * MB,
    start_ms: Date.now() - 12_000,
    chains: ["Los Angeles", "proxy"],
    rule: "domain_suffix=github.com => route(proxy)",
    ...patch,
  };
}

function stats(connections: ConnectionRow[], count = connections.length) {
  return {
    running: true,
    count,
    upload_total: 50 * MB,
    download_total: 2 * 1024 * MB,
    connections,
  };
}

async function flush(ms = 0) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

describe("ConnectionStatsCard", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    getConnectionStats.mockReset();
    getConnectionStats.mockResolvedValue(stats([row()]));
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("opens the connections page from the corner button", () => {
    const onOpen = vi.fn();
    const view = render(<ConnectionStatsCard running={false} active onOpen={onOpen} />);
    fireEvent.click(view.getByRole("button", { name: t("home.openConnections") }));
    expect(onOpen).toHaveBeenCalledOnce();
  });

  it("shows the session total and the preview in the order stats returns", async () => {
    getConnectionStats.mockResolvedValue(
      stats(
        [
          row(),
          row({ id: "small", host: "small.example", upload: 1, download: 1 }),
        ],
        8,
      ),
    );
    const view = render(<ConnectionStatsCard running active />);
    await flush();
    expect(view.getByTestId("home-stats-connections")).toHaveTextContent("8");
    expect(view.getByTestId("home-stats-download")).toHaveTextContent("2.00 GB");
    expect(view.getByTestId("home-stats-upload")).toHaveTextContent("50.00 MB");
    const targets = view.getAllByTestId("home-connection-target").map((el) => el.textContent);
    expect(targets).toEqual(["api.github.com:443", "small.example:443"]);
    expect(view.getAllByTestId("home-connection-detail")[0]).toHaveTextContent("git");
    expect(view.getAllByTestId("home-connection-detail")[0]).toHaveTextContent("proxy → Los Angeles");
    expect(view.getAllByTestId("home-connection-traffic")[0]).toHaveTextContent("18.00 MB");
    expect(getConnectionStats).toHaveBeenCalled();
  });

  it("does not poll while paused and keeps the last figures", async () => {
    const view = render(<ConnectionStatsCard running active />);
    await flush();
    expect(getConnectionStats).toHaveBeenCalledTimes(1);

    view.rerender(<ConnectionStatsCard running active paused />);
    await flush(5000);
    expect(getConnectionStats).toHaveBeenCalledTimes(1);
    expect(view.getByTestId("home-stats-connections")).toHaveTextContent("1");
    expect(view.getByTestId("home-connection-target")).toHaveTextContent("api.github.com:443");

    view.rerender(<ConnectionStatsCard running active />);
    await flush();
    expect(getConnectionStats).toHaveBeenCalledTimes(2);
  });

  it("drops stale figures after repeated failures and recovers", async () => {
    const view = render(<ConnectionStatsCard running active />);
    await flush();
    getConnectionStats.mockRejectedValue("core gone");

    // One or two misses keep the last figures.
    await flush(2000);
    expect(view.getByTestId("home-stats-connections")).toHaveTextContent("1");
    expect(view.getByTestId("home-connection-target")).toBeInTheDocument();

    await flush(1000);
    expect(view.getByTestId("home-stats-connections")).toHaveTextContent("—");
    expect(view.queryByTestId("home-connection-row")).toBeNull();
    expect(view.getByTestId("home-connections-empty")).toHaveTextContent(
      t("traffic.samplingInterrupted", { error: "core gone" }),
    );

    getConnectionStats.mockResolvedValue(
      stats([row({ id: "next", host: "next.example" })]),
    );
    await flush(1000);
    expect(view.getByTestId("home-stats-connections")).toHaveTextContent("1");
    expect(view.getByTestId("home-connection-target")).toHaveTextContent("next.example:443");
    expect(view.queryByTestId("home-connections-empty")).toBeNull();
  });

  it("shows dashes and does not poll while the core is stopped", async () => {
    const view = render(<ConnectionStatsCard running={false} active />);
    await flush(3000);
    expect(getConnectionStats).not.toHaveBeenCalled();
    expect(view.getByTestId("home-stats-download")).toHaveTextContent("—");
    expect(view.getByTestId("home-connections-empty")).toHaveTextContent(
      t("connections.stopped"),
    );
  });

  it("says when the core is running but idle", async () => {
    getConnectionStats.mockResolvedValue(stats([]));
    const view = render(<ConnectionStatsCard running active />);
    await flush();
    expect(view.getByTestId("home-stats-connections")).toHaveTextContent("0");
    expect(view.getByTestId("home-connections-empty")).toHaveTextContent(t("connections.empty"));
  });
});
