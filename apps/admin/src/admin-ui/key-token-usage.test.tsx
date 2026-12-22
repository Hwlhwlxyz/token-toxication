import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { MemoryRouter } from "react-router";
import { I18nProvider } from "@lingui/react";
import { describe, expect, it, vi } from "vite-plus/test";

import { i18n } from "../i18n";
import { adminPathId, adminPathLabel, adminRoutePath } from "../admin-routes";
import { forkNavigation } from "./key-quota-route";
import type { KeyUsageCyclesResult, StoredCycle } from "./key-quota-usage";
import { KeyTokenPage, KeyTokenUsageView, sumModelRates } from "./key-token-usage";

vi.mock("../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api")>();
  return { ...actual, getStoredToken: () => "test-token" };
});

function rate(model: string, serviceTier: string, points: number, scale: number) {
  return {
    model,
    serviceTier,
    spans: 2,
    points,
    requests: 3,
    uncachedInputTokens: 1_000_000 * scale,
    cachedInputTokens: 4_000_000 * scale,
    outputTokens: 50_000 * scale,
    cost: 72.5 * scale,
  };
}

const openCycle: StoredCycle = {
  firstSampleAt: "2026-12-08T00:00:00Z",
  closed: false,
  cycleStartedAt: "2026-12-08T00:00:00Z",
  cycleResetAt: "2026-12-15T00:00:00Z",
  observedAt: "2026-12-10T12:00:00Z",
  usedPercent: 42,
  startPercent: 0,
  externalPoints: 1.5,
  pendingPoints: 0,
  keys: [
    {
      apiKeyId: "key-laptop",
      name: "Laptop",
      points: 30,
      requests: 7,
      uncachedInputTokens: 300,
      cachedInputTokens: 3000,
      outputTokens: 30,
      models: [
        {
          model: "gpt-6.1-sol",
          serviceTier: "priority",
          points: 20,
          requests: 5,
          uncachedInputTokens: 200,
          cachedInputTokens: 2000,
          outputTokens: 20,
        },
        {
          model: "gpt-6-luna",
          serviceTier: "",
          points: 10,
          requests: 2,
          uncachedInputTokens: 100,
          cachedInputTokens: 1000,
          outputTokens: 10,
        },
      ],
    },
    {
      apiKeyId: "0123456789abcdef",
      name: null,
      points: 12,
      requests: 1,
      uncachedInputTokens: 1_234_567,
      cachedInputTokens: 0,
      outputTokens: 5,
      models: [
        {
          model: "gpt-6.1-sol",
          serviceTier: "",
          points: 12,
          requests: 1,
          uncachedInputTokens: 1_234_567,
          cachedInputTokens: 0,
          outputTokens: 5,
        },
      ],
    },
  ],
  modelRates: [rate("gpt-6.1-sol", "", 4, 1), rate("gpt-6-luna", "", 1, 1)],
};

const closedCycle: StoredCycle = {
  ...openCycle,
  firstSampleAt: "2026-12-01T00:00:00Z",
  closed: true,
  cycleStartedAt: "2026-12-01T00:00:00Z",
  usedPercent: 100,
  keys: [],
  modelRates: [rate("gpt-6.1-sol", "", 6, 1)],
};

function render(result: KeyUsageCyclesResult) {
  return renderToStaticMarkup(
    createElement(I18nProvider, { i18n }, createElement(KeyTokenUsageView, { result })),
  );
}

describe("sumModelRates", () => {
  it("adds each model and tier over the cycles, largest points first", () => {
    const rows = sumModelRates([
      openCycle,
      closedCycle,
      { ...closedCycle, modelRates: [rate("gpt-6.1-sol", "priority", 7, 1)] },
      // A cycle stored before the field existed.
      { ...closedCycle, modelRates: undefined },
    ]);
    expect(rows.map((row) => [row.model, row.serviceTier, row.points, row.spans])).toEqual([
      ["gpt-6.1-sol", "", 10, 4],
      ["gpt-6.1-sol", "priority", 7, 2],
      ["gpt-6-luna", "", 1, 2],
    ]);
    expect(rows[0].uncachedInputTokens).toBe(2_000_000);
    expect(rows[0].cost).toBe(145);
  });
});

describe("Token usage view", () => {
  const result: KeyUsageCyclesResult = {
    cycles: {
      accountId: "account-1",
      recordedAt: "2026-12-10T12:01:00Z",
      cycles: [openCycle, closedCycle],
    },
  };

  it("lists the current cycle's tokens by key and model, with a total", () => {
    const markup = render(result);

    expect(markup).toContain("Current cycle");
    expect(markup).toContain("gpt-6.1-sol [priority]");
    expect(markup).toContain("Deleted key 01234567");
    expect(markup).not.toContain("0123456789abcdef");
    expect(markup).toContain("1,234,567");
    // Total row: 8 requests, 1,234,867 uncached, 3,000 cached, 35 output.
    expect(markup).toContain("1,234,867");
    expect(markup).toContain(">3,000<");
    expect(markup).toContain(">35<");
    // Use outside the relay gets its own line, and the total adds it: 30 + 12 + 1.5.
    expect(markup).toContain("Outside this relay");
    expect(markup).not.toContain("Not attributed yet");
    expect(markup).toContain(">43.5%<");
  });

  it("estimates one percent only for models with enough points", () => {
    const markup = render(result);

    expect(markup).toContain("What one percent of the weekly quota buys");
    expect(markup).toContain("2 recorded cycle(s)");
    // gpt-6.1-sol: 10 points, 2M uncached, 8M cached, 100k output, 145 credits.
    expect(markup).toContain(">200,000<");
    expect(markup).toContain(">800,000<");
    expect(markup).toContain(">10,000<");
    expect(markup).toContain(">15<");
    // gpt-6-luna has one point.
    expect(markup).toContain("Fewer than 5 points: not enough to estimate");
  });

  it("totals each cycle and marks the one in progress", () => {
    const markup = render(result);

    expect(markup).toContain("Cycles");
    expect(markup).toContain("100.0%");
    expect(markup).toContain("42.0%");
    expect(markup.match(/In progress/g)).toHaveLength(1);
    expect(markup.match(/Ended/g)).toHaveLength(1);
  });

  it("says so when no cycle is in progress or none is recorded", () => {
    const ended = render({
      cycles: { accountId: "account-1", recordedAt: null, cycles: [closedCycle] },
    });
    expect(ended).toContain("No cycle is in progress.");
    expect(ended).toContain("The usage recorder has not run since the server started");

    const empty = render({
      cycles: { accountId: "account-1", recordedAt: "2026-12-10T12:01:00Z", cycles: [] },
    });
    expect(empty).toContain("No cycles recorded yet.");
    expect(empty).not.toContain("Current cycle");
  });

  it("reports a failed request", () => {
    expect(render({ error: "503 Service Unavailable" })).toContain(
      "Could not load token usage: 503 Service Unavailable",
    );
  });
});

describe("Token usage page", () => {
  const codex = { id: "codex-1", name: "Team Codex", authMode: "codex-device-oauth" };
  const other = { id: "gemini-1", name: "Gemini", authMode: "api-key" };

  function renderPage(accounts: Array<typeof codex>) {
    return renderToStaticMarkup(
      createElement(
        MemoryRouter,
        { initialEntries: ["/key-tokens"] },
        createElement(I18nProvider, { i18n }, createElement(KeyTokenPage, { accounts })),
      ),
    );
  }

  it("has its own navigation entry after Key Quota, labelled in both languages", () => {
    expect(adminRoutePath("key-tokens")).toBe("/key-tokens");
    expect(adminPathId("/key-tokens")).toBe("key-tokens");
    const ids: string[] = forkNavigation.map((item) => item.id);
    expect(ids.indexOf("key-tokens")).toBe(ids.indexOf("key-quota") + 1);
    const locale = i18n.locale;
    try {
      i18n.activate("en");
      expect(adminPathLabel("/key-tokens")).toBe("Token Usage");
      i18n.activate("zh");
      expect(adminPathLabel("/key-tokens")).toBe("Token 用量");
      expect(adminPathLabel("/key-quota")).toBe("Key 额度");
    } finally {
      i18n.activate(locale);
    }
  });

  it("names the Codex account, or says there is none", () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(() => new Promise(() => {})),
    );
    expect(renderPage([other, codex])).toContain("Team Codex");
    expect(renderPage([other])).toContain("No Codex subscription account yet.");
    vi.unstubAllGlobals();
  });
});
