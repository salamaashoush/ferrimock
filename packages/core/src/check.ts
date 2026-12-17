/**
 * Formal verification types for `server.check(options?)` and `services.check(options)`.
 *
 * Distinct from `server.verify(id, expected)`, which asserts runtime call counts.
 */

export type CheckCategory =
  | "routing"
  | "contract"
  | "world"
  | "machine"
  | "invariant"
  | "mcp"
  | "ai"
  | "trace"
  | "differential"
  | "linearizability";

export type CheckSeverity = "error" | "warning" | "info";

export type CheckVerdict = "proved" | "violated" | "bounded_ok" | "unchecked";

export type ReproFormat = "curl" | "vitest" | "rust" | "har";

export interface ConcreteRequest {
  method: string;
  url: string;
  host?: string;
  headers?: Array<[string, string]>;
  body?: string;
}

export interface TraceStep {
  request: ConcreteRequest;
  advanceClockMs?: number;
  expectedNote?: string;
  actualNote?: string;
}

export interface Counterexample {
  summary: string;
  steps: TraceStep[];
  loopStart?: number;
  selfVerified: boolean;
  timelineAscii?: string;
}

export interface CheckFinding {
  code: string;
  rule: string;
  category: CheckCategory;
  severity: CheckSeverity;
  verdict: CheckVerdict;
  subject: string;
  message: string;
  location?: string;
  fixHint?: string;
  counterexample?: Counterexample;
}

export interface CheckSummaryCounts {
  errors: number;
  warnings: number;
  info: number;
  accepted: number;
}

export interface CheckOptions {
  /** Verification categories to run (defaults to offline static categories). */
  rules?: CheckCategory[];
  /** Maximum exploration depth for bounded state-machine checks. */
  maxDepth?: number;
  /** Maximum automaton/state-space size before reporting unchecked. */
  maxStates?: number;
  /** Rule names or diagnostic codes to accept (e.g. `["shadowed-mock"]`, `["dead-mock"]`, `["V002"]`). */
  accept?: string[];
  /** When `true`, warnings do not cause `ok` to be `false`. */
  lenient?: boolean;
  /** OpenAPI 3.0/3.1 specifications (inline YAML/JSON strings or file paths). */
  openapi?: string[];
  /** MCP manifests (inline YAML/JSON strings or file paths). */
  mcpManifest?: string[];
  /** GraphQL SDL schemas (inline SDL strings or file paths). */
  graphql?: string[];
  /** Export a runnable counterexample reproducer in the requested format. */
  exportRepro?: ReproFormat;
  /** Optional base URL used when rendering external reproducer artifacts. */
  baseUrl?: string;
  /** Include a valid SARIF 2.1.0 document on `report.sarif`. */
  includeSarif?: boolean;
  /** Include a human-readable text summary on `report.text`. */
  includeText?: boolean;
  /** Export a Quint (`.qnt`) formal specification of declared machines on `report.quint`. */
  exportQuint?: boolean;
}

export interface ServiceCheckOptions extends CheckOptions {
  /** Directory of declarative mock files (`.yaml`, `.yml`, `.json`, `.har`, specs). */
  dir?: string;
  /** Single declarative mock file (`.yaml`, `.yml`, `.json`, `.har`). */
  file?: string;
  /** HAR 1.2/1.3 trace file path or raw HAR JSON string for offline trace verification. */
  trace?: string;
}

export interface CheckReport {
  ok: boolean;
  provedCount: number;
  violatedCount: number;
  boundedOkCount: number;
  uncheckedCount: number;
  elapsedMs: number;
  summaryCounts: CheckSummaryCounts;
  findings: CheckFinding[];
  text?: string;
  sarif?: Record<string, unknown>;
  repro?: string;
  quint?: string;
}
