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
  | "linearizability"
  | "all";

export type AiStreamProtocol =
  | "openai_chat"
  | "openai_responses"
  | "anthropic"
  | "gemini";

export type DiffMode = "safe" | "sandbox";

export type CheckHeadersInput =
  | Record<string, string>
  | Array<[string, string]>
  | string[];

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
  /** Include a valid JUnit XML report on `report.junit`. */
  includeJunit?: boolean;
  /** Include a human-readable text summary on `report.text`. */
  includeText?: boolean;
  /** Export a Quint (`.qnt`) formal specification of declared machines on `report.quint`. */
  exportQuint?: boolean;
}

export interface ServiceCheckOptions extends CheckOptions {
  /** Directory of declarative mock files (`.yaml`, `.yml`, `.json`, `.har`, specs). */
  dir?: string;
  /** Single declarative mock file (`.yaml`, `.yml`, `.json`, `.har`, or OpenAPI/MCP/GraphQL spec). */
  file?: string;
  /** HAR 1.2/1.3 trace file path or raw HAR JSON string for offline trace verification. */
  trace?: string;
}

export interface CheckMcpOptions {
  /** Streamable HTTP MCP endpoint URL (mutually exclusive with `stdio`). */
  url?: string;
  /** Stdio MCP command line to spawn and audit (mutually exclusive with `url`). */
  stdio?: string;
  /** Optional expected MCP manifest (file path or inline JSON/YAML string). */
  manifest?: string;
  /** Skip invoking tools marked `destructiveHint: true` (default: `true`). */
  safe?: boolean;
  /** Promote optional/advisory MCP checks to strict errors. */
  strict?: boolean;
  /** Extra HTTP headers (object map, `[name, value]` tuples, or `"Name: Value"` strings). */
  headers?: CheckHeadersInput;
  /** Per-request / per-probe timeout in milliseconds (default: `5000`). */
  timeoutMs?: number;
  /** Verification categories filter. */
  rules?: CheckCategory[];
  /** Rule names, aliases, or diagnostic codes to accept. */
  accept?: string[];
  /** When `true`, warnings do not fail `report.ok`. */
  lenient?: boolean;
  /** Include a human-readable text summary on `report.text`. */
  includeText?: boolean;
  /** Include a valid SARIF 2.1.0 document on `report.sarif`. */
  includeSarif?: boolean;
  /** Include a valid JUnit XML report on `report.junit`. */
  includeJunit?: boolean;
  /** Export a runnable counterexample reproducer in the requested format. */
  exportRepro?: ReproFormat;
  /** Optional base URL override for exported reproducers. */
  baseUrl?: string;
}

export interface CheckAiOptions {
  /** Target streaming LLM HTTP endpoint URL. */
  url: string;
  /** Streaming wire protocol to verify. */
  protocol: AiStreamProtocol;
  /** Extra HTTP headers (object map, `[name, value]` tuples, or `"Name: Value"` strings). */
  headers?: CheckHeadersInput;
  /** Request JSON body (defaults to a minimal streaming request for `protocol`). */
  body?: Record<string, unknown>;
  /** Optional tool parameter schemas keyed by tool name (auto-extracted from `body.tools` when omitted). */
  toolSchemas?: Record<string, Record<string, unknown>>;
  /** Request timeout in milliseconds (default: `30000`). */
  timeoutMs?: number;
  /** Verification categories filter. */
  rules?: CheckCategory[];
  /** Rule names, aliases, or diagnostic codes to accept. */
  accept?: string[];
  /** When `true`, warnings do not fail `report.ok`. */
  lenient?: boolean;
  /** Include a human-readable text summary on `report.text`. */
  includeText?: boolean;
  /** Include a valid SARIF 2.1.0 document on `report.sarif`. */
  includeSarif?: boolean;
  /** Include a valid JUnit XML report on `report.junit`. */
  includeJunit?: boolean;
  /** Export a runnable counterexample reproducer in the requested format. */
  exportRepro?: ReproFormat;
  /** Optional base URL override for exported reproducers. */
  baseUrl?: string;
}

export interface CheckAgainstOptions {
  /** Base URL of the live server to test against. */
  targetUrl: string;
  /** Directory of declarative mock files/specs. */
  dir?: string;
  /** Single declarative mock or spec file. */
  file?: string;
  /** OpenAPI 3.0/3.1 specifications (inline YAML/JSON strings or file paths). */
  openapi?: string[];
  /** Operational safety mode (`"safe"` read-only default, or `"sandbox"` stateful CRUD). */
  mode?: DiffMode;
  /** Primary `Authorization` header value. */
  authA?: string;
  /** Secondary `Authorization` header value for cross-tenant BOLA checks. */
  authB?: string;
  /** Concurrency level for active linearizability checks (requires `mode: "sandbox"`). */
  concurrency?: number;
  /** Shrink failing counterexamples via `ddmin` (default: `true`). */
  shrink?: boolean;
  /** Deterministic PRNG seed for differential fuzzing. */
  seed?: number;
  /** Maximum stateful fuzz sequences in `"sandbox"` mode (default: `16`). */
  maxSequences?: number;
  /** Maximum exploration depth (default: `12`). */
  maxDepth?: number;
  /** Maximum automaton/state-space size (default: `16384`). */
  maxStates?: number;
  /** Per-request timeout in milliseconds (default: `5000`). */
  timeoutMs?: number;
  /** Verification categories to run. */
  rules?: CheckCategory[];
  /** Rule names, aliases, or diagnostic codes to accept. */
  accept?: string[];
  /** When `true`, warnings do not fail `report.ok`. */
  lenient?: boolean;
  /** Include a human-readable text summary on `report.text`. */
  includeText?: boolean;
  /** Include a valid SARIF 2.1.0 document on `report.sarif`. */
  includeSarif?: boolean;
  /** Include a valid JUnit XML report on `report.junit`. */
  includeJunit?: boolean;
  /** Export a runnable counterexample reproducer in the requested format. */
  exportRepro?: ReproFormat;
  /** Optional base URL override for exported reproducers. */
  baseUrl?: string;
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
  junit?: string;
  repro?: string;
  quint?: string;
}
