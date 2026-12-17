import { describe, it, expect, afterEach } from "bun:test";
import {
  FerrimockInterceptor,
  http,
  HttpResponse,
  setupServer,
  type CoverageReport,
  type ExplainReport,
  type InterceptScope,
  type MockCallInfo,
  type SetupServerApi,
  type Suggestion,
  type UnmatchedReport,
} from "../src/index.js";

describe("Observability parity: setupServer & FerrimockInterceptor", () => {
  let activeServer: SetupServerApi | null = null;
  let activeInterceptor: FerrimockInterceptor | null = null;

  afterEach(() => {
    activeServer?.close();
    activeServer = null;
    activeInterceptor?.dispose();
    activeInterceptor = null;
  });

  it("tracks unmatched requests by default and supports setTrackUnmatched + resetUnmatched on setupServer", async () => {
    const server = setupServer(
      http.get("http://obs.test/api/users", () =>
        HttpResponse.json({ ok: true })
      )
    );
    activeServer = server;
    server.listen({ onUnhandledRequest: "bypass" });

    // Trigger a matched request
    const okRes = await fetch("http://obs.test/api/users");
    expect(okRes.status).toBe(200);

    // Trigger an unmatched request (real fetch fails on nonexistent host, which is fine)
    await fetch("http://127.0.0.1:1/api/missing?foo=1").catch(() => {});

    const report: UnmatchedReport = server.unmatched();
    expect(report.total).toBeGreaterThanOrEqual(1);
    expect(
      report.requests.some(
        (r) => r.method === "GET" && r.path === "/api/missing" && r.query === "foo=1"
      )
    ).toBe(true);

    // Reset unmatched clears recorded misses
    server.resetUnmatched();
    expect(server.unmatched().total).toBe(0);
    expect(server.unmatched().requests).toHaveLength(0);

    // Disabling tracking stops recording new misses
    server.setTrackUnmatched(false);
    await fetch("http://127.0.0.1:1/api/ignored").catch(() => {});
    expect(server.unmatched().total).toBe(0);

    // Re-enabling resumes recording
    server.setTrackUnmatched(true);
    await fetch("http://127.0.0.1:1/api/tracked-again").catch(() => {});
    expect(server.unmatched().total).toBe(1);
  });

  it("exposes typed coverage(), verify() with exact + expectation objects, calls(), explain(), suggestions(), and interceptScope() on setupServer", async () => {
    const usersHandler = http.get("http://api.example.com/users/123", () =>
      HttpResponse.json({ id: 123 })
    );
    const unusedHandler = http.post("http://api.example.com/orders", () =>
      HttpResponse.json({ created: true }, { status: 201 })
    );

    const server = setupServer(usersHandler, unusedHandler);
    activeServer = server;
    server.listen({ onUnhandledRequest: "bypass" });

    const handlers = server.listHandlers();
    expect(handlers).toHaveLength(2);
    const usersId = handlers.find((h) => h.methods.includes("GET"))!.id;
    const unusedId = handlers.find((h) => h.methods.includes("POST"))!.id;

    // interceptScope() reports host-pinned mode
    const scope: InterceptScope = server.interceptScope();
    expect(scope.mode).toBe("hosts");
    expect(scope.hosts).toContain("api.example.com");

    // Enable call tracking for usersId
    server.enableCallTracking(usersId);

    // Hit users endpoint twice
    await fetch("http://api.example.com/users/123?tab=profile", {
      headers: { "x-trace": "abc-1" },
    });
    await fetch("http://api.example.com/users/123", {
      headers: { "x-trace": "abc-2" },
    });

    // Coverage report
    const cov: CoverageReport = server.coverage();
    expect(cov.totalMatches).toBe(2);
    expect(cov.served).toHaveLength(1);
    expect(cov.served[0]!.mockId).toBe(usersId);
    expect(cov.served[0]!.count).toBe(2);
    expect(cov.unused).toHaveLength(1);
    expect(cov.unused[0]!.mockId).toBe(unusedId);

    // verify() with number and expectation objects
    expect(server.verify(usersId, 2)).toBe(2);
    expect(server.verify(usersId, { exactly: 2 })).toBe(2);
    expect(server.verify(usersId, { atLeast: 1 })).toBe(2);
    expect(server.verify(usersId, { atMost: 3 })).toBe(2);
    expect(server.verify(unusedId, { never: true })).toBe(0);

    expect(() => server.verify(usersId, { atLeast: 5 })).toThrow();
    expect(() => server.verify(usersId, { atMost: 1 })).toThrow();
    expect(() => server.verify(usersId, { never: true })).toThrow();
    expect(() => server.verify(usersId, {})).toThrow();

    // Call tracking: calls() + clearCalls() + disableCallTracking()
    const recorded: MockCallInfo[] = server.calls(usersId);
    expect(recorded).toHaveLength(2);
    expect(recorded[0]!.method).toBe("GET");
    expect(recorded[0]!.path).toBe("/users/123");
    expect(recorded[0]!.query).toBe("tab=profile");
    expect(recorded[0]!.headers["x-trace"]).toBe("abc-1");
    expect(recorded[0]!.timestamp).toBeTruthy();

    // clearCalls() empties recorded calls but keeps tracking active
    server.clearCalls();
    expect(server.calls(usersId)).toHaveLength(0);
    await fetch("http://api.example.com/users/123");
    expect(server.calls(usersId)).toHaveLength(1);

    // disableCallTracking() stops recording
    server.disableCallTracking(usersId);
    await fetch("http://api.example.com/users/123");
    expect(server.calls(usersId)).toHaveLength(0);

    // explain() is read-only (does not increment matchCount!)
    const beforeExplain = server.matchCount(usersId);
    const hitReport: ExplainReport = server.explain({
      method: "GET",
      url: "http://api.example.com/users/123",
    });
    expect(hitReport.matchedMockId).toBe(usersId);
    expect(hitReport.summary).toContain(usersId);
    expect(hitReport.attempts.length).toBeGreaterThanOrEqual(2);
    expect(server.matchCount(usersId)).toBe(beforeExplain);

    // explain() on a miss gives near misses
    const missReport: ExplainReport = server.explain({
      method: "GET",
      url: "http://api.example.com/users/999",
    });
    expect(missReport.matchedMockId).toBeNull();
    expect(missReport.nearMisses.length).toBeGreaterThanOrEqual(1);
    expect(missReport.nearMisses[0]!.mockId).toBe(usersId);

    // Adding a path-only handler widens interceptScope() to "all"
    server.use(http.get("/health", () => HttpResponse.text("ok")));
    expect(server.interceptScope()).toEqual({ mode: "all", hosts: [] });
  });

  it("produces suggestions() for unmatched requests on declarative mocks", async () => {
    const interceptor = new FerrimockInterceptor();
    activeInterceptor = interceptor;

    expect(interceptor.interceptScope()).toEqual({ mode: "empty", hosts: [] });

    await interceptor.addMock({
      id: "get-user-123",
      match: { method: "GET", url: "/api/users/123" },
      response: { status: 200, body: '{"id":123}' },
    });

    // Trigger misses with different numeric IDs
    expect(await interceptor.matchRequest("GET", "/api/users/456")).toBeNull();
    expect(await interceptor.matchRequest("GET", "/api/users/789")).toBeNull();

    const suggestions: Suggestion[] = interceptor.suggestions();
    expect(suggestions.length).toBeGreaterThanOrEqual(1);
    expect(suggestions[0]!.mockId).toBe("get-user-123");
    expect(suggestions[0]!.kind).toBe("parameterizeUrl");
    expect(suggestions[0]!.proposed).toBe("/api/users/:id");
    expect(suggestions[0]!.requestCount).toBe(2);
  });
});
