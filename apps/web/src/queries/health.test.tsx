import type { PropsWithChildren } from "react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useHealth } from "./health";

function healthQuery(response: Response) {
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(response));
  const queryClient = new QueryClient({ defaultOptions: { queries: { gcTime: 0 } } });
  return renderHook(useHealth, {
    wrapper: ({ children }: PropsWithChildren) => (
      <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
    ),
  });
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("browser connection", () => {
  it("checks the authenticated service directly", async () => {
    const { result } = healthQuery(Response.json({ version: "fixture" }));
    await waitFor(() => {
      expect(result.current.data?.version).toBe("fixture");
    });
    expect(fetch).toHaveBeenCalledExactlyOnceWith("/service/status", expect.anything());
  });

  it("surfaces the service's authentication error", async () => {
    const { result } = healthQuery(Response.json({ code: "auth_required" }, { status: 401 }));
    await waitFor(() => {
      expect(result.current.error).toMatchObject({ status: 401, code: "auth_required" });
    });
  });
});
