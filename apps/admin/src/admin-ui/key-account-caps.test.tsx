import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { I18nProvider } from "@lingui/react";
import { afterEach, describe, expect, it, vi } from "vite-plus/test";

import { i18n } from "../i18n";
import {
  KeyCapsView,
  loadKeyCaps,
  parsePercent,
  saveKeyCap,
  type KeyCapsResponse,
  type KeyCapsResult,
} from "./key-account-caps";

vi.mock("../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api")>();
  return { ...actual, getStoredToken: () => "test-token" };
});

const capsResponse: KeyCapsResponse = {
  accountId: "codex/1",
  cycle: {
    cycleStartedAt: "2026-12-07T00:00:00Z",
    cycleResetAt: "2026-12-14T00:00:00Z",
    observedAt: "2026-12-10T12:00:00Z",
    usedPercent: 64,
    startPercent: 0,
  },
  caps: [
    {
      apiKeyId: "key-laptop",
      name: "Laptop",
      maxPercent: 30,
      enabled: true,
      usedPercent: 31.5,
      stopped: true,
      updatedAt: "2026-12-10T00:00:00Z",
    },
    {
      apiKeyId: "key-server",
      name: "Server",
      maxPercent: 80,
      enabled: true,
      usedPercent: 20,
      stopped: false,
      updatedAt: "2026-12-10T00:00:00Z",
    },
    {
      apiKeyId: "0123456789abcdef",
      name: null,
      maxPercent: 10,
      enabled: false,
      usedPercent: 12.5,
      stopped: false,
      updatedAt: "2026-12-10T00:00:00Z",
    },
  ],
  keys: [
    { id: "key-laptop", name: "Laptop", isActive: true },
    { id: "key-server", name: "Server", isActive: true },
    { id: "key-spare", name: "Spare", isActive: true },
  ],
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

function render(result: KeyCapsResult) {
  return renderToStaticMarkup(
    createElement(
      I18nProvider,
      { i18n },
      createElement(KeyCapsView, { result, onSaved: () => {} }),
    ),
  );
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("Caps requests", () => {
  it("does not fetch without an account", () => {
    const fetchMock = stubFetch(jsonResponse(capsResponse));
    expect(loadKeyCaps(undefined)).toBeNull();
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("reads the account's caps with the admin token", async () => {
    const fetchMock = stubFetch(jsonResponse(capsResponse));
    const result = await loadKeyCaps("codex/1");

    expect(result).toEqual({ caps: capsResponse });
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe("/admin/api/key-account-caps?account=codex%2F1");
    expect(init?.method).toBeUndefined();
    expect(init?.headers).toEqual({ Authorization: "Bearer test-token" });
  });

  it("sets a cap with PUT and removes one with DELETE", async () => {
    const fetchMock = stubFetch(jsonResponse(capsResponse));
    await saveKeyCap("codex/1", "key-laptop", { maxPercent: 30, enabled: false });
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe("/admin/api/key-account-caps/codex%2F1/key-laptop");
    expect(init?.method).toBe("PUT");
    expect(JSON.parse(init?.body as string)).toEqual({ maxPercent: 30, enabled: false });
    expect(init?.headers).toEqual({
      Authorization: "Bearer test-token",
      "Content-Type": "application/json",
    });

    const removeMock = stubFetch(jsonResponse({ ...capsResponse, caps: [] }));
    const removed = await saveKeyCap("codex/1", "key-laptop", null);
    expect(removeMock.mock.calls[0][1]?.method).toBe("DELETE");
    expect(removeMock.mock.calls[0][1]?.body).toBeUndefined();
    expect(removed).toEqual({ caps: { ...capsResponse, caps: [] } });
  });

  it("reports the server's reason when a save is refused", async () => {
    stubFetch(
      jsonResponse(
        { error: { type: "bad_request", message: "maxPercent must be above 0 and at most 100" } },
        400,
      ),
    );
    expect(await saveKeyCap("codex-1", "key-laptop", { maxPercent: 0, enabled: true })).toEqual({
      error: "maxPercent must be above 0 and at most 100",
    });

    stubFetch(new Response("not json", { status: 503, statusText: "Service Unavailable" }));
    expect(await loadKeyCaps("codex-1")).toEqual({ error: "503 Service Unavailable" });
  });

  it("accepts only caps above 0 and at most 100", () => {
    expect(parsePercent("30")).toBe(30);
    expect(parsePercent(" 12.5 ")).toBe(12.5);
    expect(parsePercent("100")).toBe(100);
    for (const text of ["", "0", "-1", "100.1", "abc"]) {
      expect(parsePercent(text)).toBeNull();
    }
  });
});

describe("Caps view", () => {
  it("shows each cap, which keys are stopped until the reset, and the switched-off ones", () => {
    const markup = render({ caps: capsResponse });

    expect(markup).toContain("Caps");
    expect(markup).toContain("Laptop");
    expect(markup).toContain("31.5%");
    expect(markup).toContain("Stopped until");
    expect(markup).toContain("Below cap");
    expect(markup).toContain("Off");
    expect(markup).toContain("Deleted key 01234567");
    expect(markup).toContain('aria-label="Apply the cap of Laptop"');
    expect(markup).toContain('value="30"');
    // The switched-off cap does not count toward the total: 30 + 80 = 110.
    expect(markup).toContain("add up to 110.0%");
    // A key can still be added: Spare has no cap yet.
    expect(markup).toContain("Add cap");
  });

  it("says how much of the account was used before the cycle began", () => {
    const grown = { ...capsResponse, cycle: { ...capsResponse.cycle!, startPercent: 15 } };

    expect(render({ caps: grown })).toContain("(15.0% of it before this cycle began)");
    expect(render({ caps: capsResponse })).not.toContain("before this cycle began");
  });

  it("explains when no cycle is current and when there are no caps", () => {
    const markup = render({ caps: { ...capsResponse, cycle: null, caps: [] } });

    expect(markup).toContain("No current cycle is recorded for this account");
    expect(markup).toContain("No caps on this account.");
    expect(markup).not.toContain("add up to");
  });

  it("says when every key already has a cap", () => {
    const markup = render({
      caps: { ...capsResponse, keys: capsResponse.keys.filter((key) => key.id !== "key-spare") },
    });

    expect(markup).toContain("Every key already has a cap on this account.");
    expect(markup).not.toContain("Add cap");
  });

  it("reports a failed load", () => {
    expect(render({ error: "503 Service Unavailable" })).toContain(
      "Could not load caps: 503 Service Unavailable",
    );
  });

  it("is written in Chinese too", () => {
    const locale = i18n.locale;
    try {
      i18n.activate("zh");
      const markup = render({ caps: capsResponse });
      expect(markup).toContain("份额上限");
      expect(markup).toContain("已停，");
      expect(markup).toContain("已关闭");
    } finally {
      i18n.activate(locale);
    }
  });
});
