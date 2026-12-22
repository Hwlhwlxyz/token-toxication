import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { MemoryRouter } from "react-router";
import { I18nProvider } from "@lingui/react";
import { afterEach, describe, expect, it, vi } from "vite-plus/test";

import { i18n } from "../i18n";
import { adminNavigation, adminPathId, adminPathLabel, adminRoutePath } from "../admin-routes";
import { ForkNavigation } from "./fork-pages";
import { forkNavigation } from "./key-quota-route";
import {
  KeyQuotaCyclesView,
  KeyQuotaPage,
  KeyQuotaUsageView,
  loadKeyUsage,
  loadKeyUsageCycles,
  type KeyUsageCyclesResult,
  type KeyUsageResult,
} from "./key-quota-usage";

vi.mock("../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api")>();
  return { ...actual, getStoredToken: () => "test-token" };
});

const cycle = {
  cycleStartedAt: "2026-12-07T00:00:00Z",
  cycleResetAt: "2026-12-14T00:00:00Z",
  observedAt: "2026-12-10T12:00:00Z",
  usedPercent: 16,
  startPercent: 0,
  keys: [
    {
      apiKeyId: "key-named-0001",
      name: "Build server",
      points: 3.9,
      provisionalPoints: 0,
      requests: 12,
      uncachedInputTokens: 0,
      cachedInputTokens: 0,
      outputTokens: 0,
    },
    {
      apiKeyId: "0123456789abcdef",
      name: null,
      points: 2.1,
      provisionalPoints: 0,
      requests: 4,
      uncachedInputTokens: 0,
      cachedInputTokens: 0,
      outputTokens: 0,
    },
  ],
  externalPoints: 10,
  pendingPoints: 0,
};

function stubFetch(response: Response) {
  const fetchMock = vi.fn((_input: RequestInfo | URL, _init?: RequestInit) =>
    Promise.resolve(response),
  );
  vi.stubGlobal("fetch", fetchMock);
  return fetchMock;
}

function jsonResponse(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

function render(result: KeyUsageResult) {
  return renderToStaticMarkup(
    createElement(I18nProvider, { i18n }, createElement(KeyQuotaUsageView, { result })),
  );
}

async function loadAndRender(accountId: string) {
  const request = loadKeyUsage(accountId);
  expect(request).not.toBeNull();
  return render(await request!);
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("Current cycle", () => {
  it("does not fetch without an account", () => {
    const fetchMock = stubFetch(jsonResponse({ runningRequests: 0, cycle: null }));

    expect(loadKeyUsage(undefined)).toBeNull();
    expect(loadKeyUsage("")).toBeNull();
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("lists each key, deleted keys and usage outside the relay", async () => {
    const fetchMock = stubFetch(
      jsonResponse({ accountId: "account/1", runningRequests: 0, cycle }),
    );

    const markup = await loadAndRender("account/1");

    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe("/admin/api/provider-accounts/account%2F1/codex/key-usage");
    expect(init?.headers).toEqual({ Authorization: "Bearer test-token" });

    expect(markup).toContain("Current cycle");
    expect(markup).toContain("Build server");
    expect(markup).toContain("3.9%");
    expect(markup).toContain("Deleted key 01234567");
    expect(markup).not.toContain("0123456789abcdef");
    expect(markup).toContain("Outside this relay");
    expect(markup).toContain("10.0%");
    expect(markup).not.toContain("Not attributed yet");
  });

  it("explains when the account has no weekly samples yet", async () => {
    stubFetch(jsonResponse({ accountId: "account-1", runningRequests: 0, cycle: null }));

    const markup = await loadAndRender("account-1");

    expect(markup).toContain("No weekly quota samples for this account yet.");
    expect(markup).not.toContain("<table");
  });

  it("reports a failed request with its status", async () => {
    stubFetch(new Response("unavailable", { status: 503, statusText: "Service Unavailable" }));

    const markup = await loadAndRender("account-1");

    expect(markup).toContain("Could not load key usage");
    expect(markup).toContain("503 Service Unavailable");
  });

  it("names models that have no configured price", () => {
    const html = render({
      usage: { runningRequests: 0, cycle: { ...cycle, unpricedModels: ["new-model", "other"] } },
    });

    expect(html).toContain("No price configured for: new-model, other.");
    expect(render({ usage: { runningRequests: 0, cycle } })).not.toContain("No price configured");
  });

  it("lists what was used before a cycle that began when quota came back", () => {
    const html = render({ usage: { runningRequests: 0, cycle: { ...cycle, startPercent: 10 } } });

    expect(html).toContain("Used before this cycle began");
    expect(html).toContain("10.0%");
    expect(render({ usage: { runningRequests: 0, cycle } })).not.toContain("before this cycle");
  });
});

const tokenCounts = { uncachedInputTokens: 0, cachedInputTokens: 0, outputTokens: 0 };

const closedCycle = {
  firstSampleAt: "2026-11-30T00:05:00Z",
  closed: true,
  cycleStartedAt: "2026-11-30T00:00:00Z",
  cycleResetAt: "2026-12-07T00:00:00Z",
  observedAt: "2026-12-05T18:00:00Z",
  usedPercent: 100,
  startPercent: 0,
  externalPoints: 7.5,
  pendingPoints: 0,
  keys: [
    {
      apiKeyId: "key-named-0001",
      name: "Build server",
      points: 60.4,
      requests: 300,
      uncachedInputTokens: 1234567,
      cachedInputTokens: 8901234,
      outputTokens: 45678,
      models: [
        {
          model: "gpt-5-codex",
          serviceTier: "priority",
          points: 50.2,
          requests: 200,
          uncachedInputTokens: 1234000,
          cachedInputTokens: 8900000,
          outputTokens: 45000,
        },
        {
          model: "gpt-5-mini",
          serviceTier: "",
          points: 10.2,
          requests: 100,
          uncachedInputTokens: 567,
          cachedInputTokens: 1234,
          outputTokens: 678,
        },
      ],
    },
    {
      apiKeyId: "0123456789abcdef",
      name: null,
      points: 32.1,
      requests: 40,
      ...tokenCounts,
      models: [{ model: "gpt-5", serviceTier: "", points: 32.1, requests: 40, ...tokenCounts }],
    },
  ],
};

const openCycle = {
  firstSampleAt: "2026-12-07T00:05:00Z",
  closed: false,
  cycleStartedAt: "2026-12-07T00:00:00Z",
  cycleResetAt: "2026-12-14T00:00:00Z",
  observedAt: "2026-12-10T12:00:00Z",
  usedPercent: 18,
  startPercent: 0,
  externalPoints: 0,
  pendingPoints: 2,
  keys: [
    {
      apiKeyId: "key-other-0002",
      name: "Laptop",
      points: 16,
      requests: 9,
      ...tokenCounts,
      models: [{ model: "gpt-5", serviceTier: "", points: 16, requests: 9, ...tokenCounts }],
    },
  ],
};

function renderCycles(result: KeyUsageCyclesResult) {
  return renderToStaticMarkup(
    createElement(I18nProvider, { i18n }, createElement(KeyQuotaCyclesView, { result })),
  );
}

async function loadAndRenderCycles(accountId: string) {
  const request = loadKeyUsageCycles(accountId);
  expect(request).not.toBeNull();
  return renderCycles(await request!);
}

describe("Past cycles", () => {
  it("does not fetch without an account", () => {
    const fetchMock = stubFetch(jsonResponse({ accountId: "a", recordedAt: null, cycles: [] }));

    expect(loadKeyUsageCycles(undefined)).toBeNull();
    expect(loadKeyUsageCycles("")).toBeNull();
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("lists closed and in-progress cycles with each key and model", async () => {
    const fetchMock = stubFetch(
      jsonResponse({
        accountId: "account/1",
        recordedAt: "2026-12-10T12:01:00Z",
        cycles: [openCycle, closedCycle],
      }),
    );

    const markup = await loadAndRenderCycles("account/1");

    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe("/admin/api/provider-accounts/account%2F1/codex/key-usage/cycles");
    expect(init?.headers).toEqual({ Authorization: "Bearer test-token" });

    expect(markup).toContain("Past cycles");
    expect(markup.match(/<details/g)).toHaveLength(2);
    // Newest first, and only the open cycle is marked in progress.
    expect(markup.indexOf("Laptop")).toBeLessThan(markup.indexOf("Build server"));
    expect(markup.match(/in progress/g)).toHaveLength(1);
    expect(markup).toContain("Laptop 16.0%");
    expect(markup).toContain("Build server 60.4%");
    expect(markup).toContain("Deleted key 01234567 32.1%");
    expect(markup).toContain("Outside this relay 7.5%");
    // A rise not explained yet shows only on the cycle that has one.
    expect(markup.match(/Not attributed yet 2\.0%/g)).toHaveLength(1);
    expect(markup).not.toContain("0123456789abcdef");
    expect(markup).toContain("100.0%");

    expect(markup).toContain("gpt-5-codex [priority]");
    expect(markup).toContain("gpt-5-mini");
    expect(markup).not.toContain("gpt-5-mini [");
    expect(markup).toContain("50.2%");
    expect(markup).toContain("1,234,000");
    expect(markup).toContain("8,900,000");
    expect(markup).toContain("45,000");

    expect(markup).not.toContain("The usage recorder has not run");
    expect(markup).not.toContain("No cycles recorded yet.");
  });

  it("warns when the recorder has not run since the server started", () => {
    const markup = renderCycles({
      cycles: { accountId: "account-1", recordedAt: null, cycles: [closedCycle] },
    });

    expect(markup).toContain(
      "The usage recorder has not run since the server started, so this history may be out of date.",
    );
    expect(markup).toContain("<details");
  });

  it("explains when no cycles are recorded yet", () => {
    const markup = renderCycles({
      cycles: { accountId: "account-1", recordedAt: "2026-12-10T12:01:00Z", cycles: [] },
    });

    expect(markup).toContain("No cycles recorded yet.");
    expect(markup).not.toContain("<details");
  });

  it("reports a failed request with its status", async () => {
    stubFetch(new Response("unavailable", { status: 503, statusText: "Service Unavailable" }));

    const markup = await loadAndRenderCycles("account-1");

    expect(markup).toContain("Could not load past cycles");
    expect(markup).toContain("503 Service Unavailable");
  });
});

describe("Key quota page", () => {
  const codex = { id: "codex-1", name: "Team Codex", authMode: "codex-device-oauth" };
  const second = { id: "codex-2", name: "Spare Codex", authMode: "codex-device-oauth" };
  const other = { id: "gemini-1", name: "Gemini", authMode: "api-key" };

  function renderPage(accounts: Array<typeof codex>, entry = "/key-quota") {
    return renderToStaticMarkup(
      createElement(
        MemoryRouter,
        { initialEntries: [entry] },
        createElement(I18nProvider, { i18n }, createElement(KeyQuotaPage, { accounts })),
      ),
    );
  }

  it("has its own navigation entry, labelled in both languages without the catalogs", () => {
    expect(adminRoutePath("key-quota")).toBe("/key-quota");
    expect(adminPathId("/key-quota")).toBe("key-quota");
    // A fork entry, kept out of upstream's list: see the sidebar test below.
    expect(forkNavigation.some((item) => item.id === "key-quota")).toBe(true);
    expect(adminNavigation.some((item) => item.id === "key-quota")).toBe(false);
    const locale = i18n.locale;
    try {
      i18n.activate("en");
      expect(adminPathLabel("/key-quota")).toBe("Key Quota");
      i18n.activate("zh");
      expect(adminPathLabel("/key-quota")).toBe("Key 额度");
      // The catalog's own entries are still there.
      expect(adminPathLabel("/analytics")).not.toBe("Metrics");
    } finally {
      i18n.activate(locale);
    }
  });

  it("puts the fork's sidebar entries after a separator, marking the current page", () => {
    const sidebar = (entry: string) =>
      renderToStaticMarkup(
        createElement(
          MemoryRouter,
          { initialEntries: [entry] },
          createElement(I18nProvider, { i18n }, createElement(ForkNavigation)),
        ),
      );
    const markup = sidebar("/key-quota");

    // The separator comes first, then the entries in order.
    const separator = markup.indexOf('data-slot="separator"');
    const quota = markup.indexOf('href="/key-quota"');
    const tokens = markup.indexOf('href="/key-tokens"');
    expect(separator).toBeGreaterThanOrEqual(0);
    expect(separator).toBeLessThan(quota);
    expect(quota).toBeLessThan(tokens);
    // Only the entry of the page shown is highlighted.
    const entry = (href: string, html: string) =>
      html.slice(html.lastIndexOf("<a", html.indexOf(href)), html.indexOf(href));
    expect(entry('href="/key-quota"', markup)).toContain("bg-secondary");
    expect(entry('href="/key-tokens"', markup)).not.toContain("bg-secondary");
    expect(entry('href="/key-quota"', sidebar("/keys"))).not.toContain("bg-secondary");
  });

  it("says so when there is no Codex subscription account", () => {
    const fetchMock = stubFetch(jsonResponse({}));
    const markup = renderPage([other]);

    expect(markup).toContain("No Codex subscription account yet.");
    expect(markup).not.toContain("Refresh");
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("names the only Codex account and offers a choice once there are several", () => {
    stubFetch(jsonResponse({}));
    const single = renderPage([other, codex]);
    expect(single).toContain("Team Codex");
    expect(single).toContain("Refresh");
    expect(single).toContain("Loading…");
    expect(single).not.toContain('aria-label="Account"');

    const several = renderPage([codex, other, second], "/key-quota?account=codex-2");
    // The chooser shows its value only once mounted, so only its presence is checked.
    expect(several).toContain('aria-label="Account"');
    expect(several).not.toContain("Gemini");
  });
});
