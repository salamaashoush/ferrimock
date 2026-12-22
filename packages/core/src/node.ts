/**
 * MSW-compatible Node entry point: `setupServer` over the interceptor.
 *
 * ```ts
 * import { setupServer } from "ferrimock/node";
 * import { http, HttpResponse } from "ferrimock";
 *
 * const server = setupServer(
 *   http.get("/api/user", () => HttpResponse.json({ name: "John" }))
 * );
 * server.listen({ onUnhandledRequest: "error" });
 * ```
 */

import {
  FerrimockInterceptor,
  type AnyHandler,
  type ApplyOptions,
  type CoverageReport,
  type ExplainReport,
  type ExplainRequest,
  type HarLoadOptions,
  type InterceptScope,
  type ListedHandler,
  type MachineCoverageReport,
  type MachineFireResult,
  type MockCallInfo,
  type Suggestion,
  type UnhandledRequestStrategy,
  type UnmatchedReport,
  type UrlMatchingMode,
  type VerifyExpectation,
} from "./interceptor.js";
export type { HarLoadOptions, UrlMatchingMode };
import type { LifecycleEvents } from "./events.js";
import type { UnhandledFrameStrategy } from "./frames.js";
import type { CheckOptions, CheckReport } from "./check.js";

export type {
  AiStreamProtocol,
  CheckAgainstOptions,
  CheckAiOptions,
  CheckCategory,
  CheckFinding,
  CheckHeadersInput,
  CheckMcpOptions,
  CheckOptions,
  CheckReport,
  CheckSeverity,
  CheckSummaryCounts,
  CheckVerdict,
  ConcreteRequest,
  Counterexample,
  DiffMode,
  ReproFormat,
  ServiceCheckOptions,
  TraceStep,
} from "./check.js";

export interface ListenOptions {
  onUnhandledRequest?: UnhandledRequestStrategy;
  /** MSW 3's name for it, which covers WebSocket connections by what they are. */
  onUnhandledFrame?: UnhandledFrameStrategy;
}

export interface SetupServerApi {
  listen(options?: ListenOptions): void;
  close(): void;
  use(...handlers: AnyHandler[]): void;
  addMock(config: Record<string, unknown>): Promise<string>;
  loadMocks(dir: string, options?: HarLoadOptions): Promise<number>;
  loadMockFile(file: string, options?: HarLoadOptions): Promise<number>;
  resetHandlers(...nextHandlers: AnyHandler[]): void;
  restoreHandlers(): void;
  listHandlers(): ListedHandler[];
  matchCount(id: string): number;
  matchCounts(): Array<{ mockId: string; count: number }>;
  resetMatchCounts(): void;
  coverage(): CoverageReport;
  unmatched(): UnmatchedReport;
  setTrackUnmatched(enabled: boolean): void;
  resetUnmatched(): void;
  verify(id: string, expected: number | VerifyExpectation): number;
  check(options?: CheckOptions): CheckReport;
  enableCallTracking(id: string, maxCalls?: number): void;
  disableCallTracking(id: string): void;
  calls(id: string): MockCallInfo[];
  clearCalls(id?: string): void;
  explain(req: ExplainRequest): ExplainReport;
  suggestions(): Suggestion[];
  interceptScope(): InterceptScope;
  resetMachines(): void;
  resetChaos(): void;
  machineState(machine: string, key?: string): string | undefined;
  machineCan(machine: string, event: string, key?: string): boolean;
  machineFire(machine: string, event: string, key?: string): MachineFireResult;
  machineSet(machine: string, key: string, state: string): void;
  machineCoverage(): MachineCoverageReport;
  boundary<Args extends unknown[], R>(
    callback: (...args: Args) => R
  ): (...args: Args) => R;
  events: LifecycleEvents;
}

/**
 * Create an MSW-compatible mock server for Node.
 *
 * `listen()` patches fetch, XMLHttpRequest, and http.ClientRequest;
 * `close()` restores them. Defaults `onUnhandledRequest` to `"warn"`
 * (MSW's default); pass `"bypass"` to silence it.
 */
export function setupServer(...handlers: AnyHandler[]): SetupServerApi {
  const interceptor = new FerrimockInterceptor();
  if (handlers.length > 0) {
    interceptor.useHandlers(handlers);
  }

  return {
    listen(options?: ListenOptions): void {
      const applyOptions: ApplyOptions = {
        onUnhandledRequest: options?.onUnhandledRequest ?? "warn",
        onUnhandledFrame: options?.onUnhandledFrame,
      };
      interceptor.apply(applyOptions);
    },
    close(): void {
      interceptor.dispose();
    },
    use(...runtimeHandlers: AnyHandler[]): void {
      interceptor.use(...runtimeHandlers);
    },
    addMock(config: Record<string, unknown>): Promise<string> {
      return interceptor.addMock(config);
    },
    loadMocks(dir: string, options?: HarLoadOptions): Promise<number> {
      return interceptor.loadMocks(dir, options);
    },
    loadMockFile(file: string, options?: HarLoadOptions): Promise<number> {
      return interceptor.loadMockFile(file, options);
    },
    resetHandlers(...nextHandlers: AnyHandler[]): void {
      interceptor.resetHandlers(...nextHandlers);
    },
    restoreHandlers(): void {
      interceptor.restoreHandlers();
    },
    listHandlers() {
      return interceptor.listHandlers();
    },
    matchCount(id: string) {
      return interceptor.matchCount(id);
    },
    matchCounts() {
      return interceptor.matchCounts();
    },
    resetMatchCounts() {
      interceptor.resetMatchCounts();
    },
    coverage() {
      return interceptor.coverage();
    },
    unmatched() {
      return interceptor.unmatched();
    },
    setTrackUnmatched(enabled: boolean) {
      interceptor.setTrackUnmatched(enabled);
    },
    resetUnmatched() {
      interceptor.resetUnmatched();
    },
    verify(id: string, expected: number | VerifyExpectation) {
      return interceptor.verify(id, expected);
    },
    check(options?: CheckOptions): CheckReport {
      return interceptor.check(options);
    },
    enableCallTracking(id: string, maxCalls?: number) {
      interceptor.enableCallTracking(id, maxCalls);
    },
    disableCallTracking(id: string) {
      interceptor.disableCallTracking(id);
    },
    calls(id: string) {
      return interceptor.calls(id);
    },
    clearCalls(id?: string) {
      interceptor.clearCalls(id);
    },
    explain(req: ExplainRequest) {
      return interceptor.explain(req);
    },
    suggestions() {
      return interceptor.suggestions();
    },
    interceptScope() {
      return interceptor.interceptScope();
    },
    resetMachines() {
      interceptor.resetMachines();
    },
    resetChaos() {
      interceptor.resetChaos();
    },
    machineState(machine: string, key?: string) {
      return interceptor.machineState(machine, key);
    },
    machineCan(machine: string, event: string, key?: string) {
      return interceptor.machineCan(machine, event, key);
    },
    machineFire(machine: string, event: string, key?: string) {
      return interceptor.machineFire(machine, event, key);
    },
    machineSet(machine: string, key: string, state: string) {
      interceptor.machineSet(machine, key, state);
    },
    machineCoverage() {
      return interceptor.machineCoverage();
    },
    boundary(callback) {
      return interceptor.boundary(callback);
    },
    events: interceptor.events,
  };
}
