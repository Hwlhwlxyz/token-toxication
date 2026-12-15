import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { I18nProvider } from "@lingui/react";
import { afterEach, describe, expect, it, vi } from "vite-plus/test";

import { i18n } from "../i18n";
import { KeyQuotaUsageView, loadKeyUsage, type KeyUsageResult } from "./key-quota-usage";

vi.mock("../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api")>();
  return { ...actual, getStoredToken: () => "test-token" };
});

const cycle = {
  cycleStartedAt: "2026-12-07T00:00:00Z",
  cycleResetAt: "2026-12-14T00:00:00Z",
  observedAt: "2026-12-10T12:00:00Z",
  usedPercent: 16,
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

async function loadAndRender(accountId: string, sampledAfter: unknown) {
  const request = loadKeyUsage(accountId, sampledAfter);
  expect(request).not.toBeNull();
  return render(await request!);
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("Weekly quota by API key", () => {
  it("does not fetch until the account has a fresh sample", () => {
    const fetchMock = stubFetch(jsonResponse({ runningRequests: 0, cycle: null }));

    expect(loadKeyUsage("account-1", null)).toBeNull();
    expect(loadKeyUsage("account-1", undefined)).toBeNull();
    expect(loadKeyUsage(undefined, { sampled: true })).toBeNull();
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("lists each key, deleted keys and usage outside the relay", async () => {
    const fetchMock = stubFetch(
      jsonResponse({ accountId: "account/1", runningRequests: 0, cycle }),
    );

    const markup = await loadAndRender("account/1", { sampled: true });

    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe("/admin/api/provider-accounts/account%2F1/codex/key-usage");
    expect(init?.headers).toEqual({ Authorization: "Bearer test-token" });

    expect(markup).toContain("Weekly quota by API key");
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

    const markup = await loadAndRender("account-1", { sampled: true });

    expect(markup).toContain("No weekly quota samples for this account yet.");
    expect(markup).not.toContain("<table");
  });

  it("reports a failed request with its status", async () => {
    stubFetch(new Response("unavailable", { status: 503, statusText: "Service Unavailable" }));

    const markup = await loadAndRender("account-1", { sampled: true });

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
});
